use crate::{Action, Client, FileQuery, Handler, HttpRequest, Request, error};
use axum::{
  Extension, Json,
  extract::{ConnectInfo, Path, Query, State},
  http::{Method, StatusCode, header},
  middleware::Next,
  response::{Html, IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use std::{
  io,
  net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener},
  sync::{Arc, Mutex},
};
use uuid::Uuid;

struct Grant {
  token: Uuid,
  path: String,
  thumbnail: bool,
}

struct Access {
  api_key: String,
  port: u16,
  lan: Option<SocketAddrV4>,
  remote_key: String,
  // One grant each for current audio and cover. Clients cannot supply paths.
  media: Mutex<[Option<Grant>; 2]>,
}

#[derive(Clone)]
pub struct Config(Arc<Access>);

impl Config {
  /// Without a LAN address both remote control and media grants are disabled.
  pub fn new(api_key: String, lan_ip: Option<Ipv4Addr>, port: u16) -> Self {
    Self(Arc::new(Access {
      api_key,
      port,
      lan: lan_ip
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .map(|ip| SocketAddrV4::new(ip, port)),
      remote_key: Uuid::new_v4().to_string(),
      media: Mutex::new([None, None]),
    }))
  }

  pub(super) fn verify(&self, listener: &TcpListener) -> io::Result<()> {
    if listener.local_addr()?.port() != self.0.port {
      Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "wrong listener port",
      ))
    } else {
      Ok(())
    }
  }

  /// Only call this for media the player has already selected.
  /// Issuing another URL of the same kind revokes the old grant.
  pub fn cast_url(&self, path: &str, thumbnail: bool) -> Result<String, String> {
    let host = self.0.lan.ok_or("LAN address unavailable")?;
    let token = Uuid::new_v4();
    let grant = Grant {
      token,
      path: path.to_owned(),
      thumbnail,
    };
    self.0.media.lock().unwrap()[usize::from(thumbnail)] = Some(grant);
    Ok(format!("http://{host}/cast/{token}"))
  }

  pub fn revoke_media(&self) {
    *self.0.media.lock().unwrap() = [None, None];
  }
}

impl Request {
  pub(super) fn allow_remote(&self) -> bool {
    match self {
      Self::Action(Action::Activate) => false,
      Self::Action(Action::Next { times, .. } | Action::Prev { times, .. }) => *times == 1,
      Self::State
      | Self::Action(_)
      | Self::Devices { .. }
      | Self::ChangeDevice(_)
      | Self::AlbumArt => true,
      Self::ChangeSetting { name, value } => {
        name == "volume" && value.as_f64().is_some_and(|v| (0.0..=100.0).contains(&v))
      }
      _ => false,
    }
  }
}

fn desktop_image(request: &HttpRequest) -> bool {
  if !matches!(request.uri().path(), "/file/" | "/file")
    || !matches!(*request.method(), Method::GET | Method::HEAD)
    || !Query::<FileQuery>::try_from_uri(request.uri()).is_ok_and(|q| {
      q.thumbnail_only && !q.path.replace('\\', "/").starts_with("//") && !q.path.contains("://")
    })
  {
    return false;
  }
  let tauri = |origin: &str| {
    matches!(
      origin,
      "http://tauri.localhost" | "https://tauri.localhost" | "tauri://localhost"
    ) || (cfg!(debug_assertions) && origin == "http://localhost:14421")
  };
  let headers = request.headers();
  if let Some(origin) = headers.get(header::ORIGIN) {
    return origin.to_str().is_ok_and(tauri);
  }
  if let Some(referer) = headers.get(header::REFERER) {
    return referer
      .to_str()
      .is_ok_and(|s| tauri(s.trim_end_matches('/')));
  }
  // WebView2 may omit both headers on a no-referrer image request.
  headers
    .get("sec-fetch-dest")
    .is_some_and(|dest| dest == "image")
}

fn reject() -> Response {
  error(StatusCode::FORBIDDEN, "access denied")
}

/// Check both the peer and the authority before accepting local requests.
/// LAN credentials grant a smaller set of commands and cannot authorize file access.
pub(super) async fn authorize(
  State((config, handler)): State<(Config, Handler)>,
  ConnectInfo(peer): ConnectInfo<SocketAddr>,
  mut request: HttpRequest,
  next: Next,
) -> Response {
  let access = &config.0;
  let headers = request.headers();
  let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
    return reject();
  };
  let key = headers.get("x-api-key");
  let path = request.uri().path();
  let local = peer.ip().is_loopback()
    && (host == format!("localhost:{}", access.port)
      || host == format!("127.0.0.1:{}", access.port));

  if local {
    let browser = headers.contains_key(header::ORIGIN)
      || headers.contains_key(header::REFERER)
      || headers.keys().any(|k| k.as_str().starts_with("sec-fetch-"));
    if browser && !desktop_image(&request) {
      return reject();
    }
    if request.method() == Method::POST
      && matches!(
        path,
        "/modify-queue/" | "/metadata/" | "/play/" | "/timer/" | "/change-setting/"
      )
      && (access.api_key.is_empty() || !key.is_some_and(|k| k == access.api_key.as_str()))
    {
      return error(StatusCode::UNAUTHORIZED, "API key required");
    }
  } else {
    if !access.lan.is_some_and(|lan| host == lan.to_string()) {
      return reject();
    }
    // The page and Cast routes validate their own, distinct URL credentials.
    if path != "/"
      && !path.starts_with("/cast/")
      && (!key.is_some_and(|key| key == access.remote_key.as_str())
        || headers
          .get(header::ORIGIN)
          .is_some_and(|o| o != format!("http://{host}").as_str())
        || matches!(path, "/web-url/" | "/running/"))
    {
      return reject();
    }
  }

  let policy = if path == "/" {
    "default-src 'none'; frame-ancestors 'none'; connect-src 'self'; style-src 'unsafe-inline'; script-src 'unsafe-inline'"
  } else {
    "default-src 'none'; frame-ancestors 'none'"
  };
  request.extensions_mut().insert(Client {
    handler,
    remote: !local,
  });
  let mut response = next.run(request).await;
  let headers = response.headers_mut();
  headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
  headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
  headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
  headers.insert(header::CONTENT_SECURITY_POLICY, policy.parse().unwrap());
  response
}

pub(super) async fn web_url(State(config): State<Config>) -> Response {
  let Some(host) = config.0.lan else {
    return error(
      StatusCode::SERVICE_UNAVAILABLE,
      "could not determine a LAN address",
    );
  };
  Json(json!({
    "ip":host.ip(),
    "port":config.0.port,
    "url":format!("http://{host}/?api_key={}",config.0.remote_key)
  }))
  .into_response()
}

#[derive(Deserialize)]
pub(super) struct PageKey {
  api_key: Option<String>,
}

pub(super) async fn remote_page(
  State(config): State<Config>,
  Query(key): Query<PageKey>,
) -> Response {
  if key.api_key.as_ref() != Some(&config.0.remote_key) {
    return reject();
  }
  Html(include_str!("remote.html")).into_response()
}

pub(super) async fn cast(
  State(config): State<Config>,
  Extension(client): Extension<Client>,
  Path(token): Path<String>,
  request: HttpRequest,
) -> Response {
  let Ok(token) = Uuid::parse_str(&token) else {
    return reject();
  };
  let grant = config
    .0
    .media
    .lock()
    .unwrap()
    .iter()
    .flatten()
    .find(|g| g.token == token)
    .map(|g| {
      if g.path == "System Audio" && !g.thumbnail {
        Request::Capture
      } else {
        Request::File {
          path: g.path.clone(),
          thumbnail: g.thumbnail,
        }
      }
    });
  let Some(command) = grant else {
    return reject();
  };
  let mut response = if request.method() == Method::OPTIONS {
    StatusCode::NO_CONTENT.into_response()
  } else {
    // The grant supplies the only path. Query parameters never reach the player.
    Client {
      remote: false,
      ..client
    }
    .dispatch(command, Some(request))
    .await
  };
  let headers = response.headers_mut();
  headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
  headers.insert(
    header::ACCESS_CONTROL_ALLOW_METHODS,
    "GET, HEAD, OPTIONS".parse().unwrap(),
  );
  headers.insert(
    header::ACCESS_CONTROL_ALLOW_HEADERS,
    "Range, Content-Type".parse().unwrap(),
  );
  headers.insert(
    header::ACCESS_CONTROL_EXPOSE_HEADERS,
    "Accept-Ranges, Content-Length, Content-Range"
      .parse()
      .unwrap(),
  );
  response
}
