//! Music Caster's HTTP boundary. The Tauri host owns the listener and player.
//! Construct and serve this only after the host has selected the experimental backend.

mod access;

use std::{
  future::Future,
  net::{SocketAddr, TcpListener},
  path::PathBuf,
  pin::Pin,
  sync::Arc,
};

pub use access::Config;
pub use axum::body::Body;
use axum::{
  Extension, Json, Router,
  extract::{DefaultBodyLimit, Path, Query, Request as HttpRequest},
  http::{StatusCode, header},
  middleware,
  response::{IntoResponse, Response},
  routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_http::services::ServeFile;

#[derive(Debug, PartialEq)]
pub enum Request {
  /// Only a valid media grant can issue this command.
  Capture,
  State,
  UpdatePlayback,
  Exit,
  Action(Action),
  Play {
    uris: Vec<String>,
    queue: bool,
    play_next: bool,
    device: Option<String>,
  },
  ChangeSetting {
    name: String,
    value: Value,
  },
  RefreshDevices,
  RescanLibrary,
  Devices {
    friendly: bool,
  },
  ChangeDevice(String),
  GetTimer,
  SetTimer(String),
  AlbumArt,
  File {
    path: String,
    thumbnail: bool,
  },
  ModifyQueue {
    action: QueueAction,
    indices: Vec<usize>,
  },
  Metadata(String),
  SetMetadata(Value),
  SearchArtwork {
    title: String,
    artist: String,
  },
}

#[derive(Debug, PartialEq)]
pub enum Action {
  Play,
  Pause,
  Stop,
  Activate,
  Next {
    times: usize,
    ignore_timestamps: bool,
  },
  Prev {
    times: usize,
    ignore_timestamps: bool,
  },
  Seek(f64),
  Repeat,
  Shuffle,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueAction {
  NextUp,
  Remove,
  Clear,
}

#[derive(Debug)]
pub enum Reply {
  Json(Value),
  Text(String),
  Image {
    mime: String,
    data: Vec<u8>,
  },
  /// Only return a validated, playable audio path. Never echo a raw query parameter.
  File(PathBuf),
  Stream {
    mime: String,
    body: Body,
  },
  Empty,
}

type Handler =
  Arc<dyn Fn(Request) -> Pin<Box<dyn Future<Output = Result<Reply, String>> + Send>> + Send + Sync>;

#[derive(Clone)]
struct Client {
  handler: Handler,
  remote: bool,
}

fn error(status: StatusCode, message: &str) -> Response {
  (status, Json(json!({"error": message}))).into_response()
}

impl Client {
  async fn send(&self, command: Request) -> Response {
    self.dispatch(command, None).await
  }

  async fn dispatch(&self, command: Request, file_request: Option<HttpRequest>) -> Response {
    if self.remote && !command.allow_remote() {
      return error(StatusCode::FORBIDDEN, "local client required");
    }
    let remote_status = self.remote && matches!(command, Request::State);
    match (self.handler)(command).await {
      Ok(Reply::Json(mut value)) => {
        if remote_status && let Some(status) = value.as_object_mut() {
          status.remove("queue");
          status.remove("file_name");
        }
        Json(value).into_response()
      }
      Ok(Reply::Text(text)) => text.into_response(),
      Ok(Reply::Image { mime, data }) => ([(header::CONTENT_TYPE, mime)], data).into_response(),
      Ok(Reply::Stream { mime, body }) => ([(header::CONTENT_TYPE, mime)], body).into_response(),
      Ok(Reply::File(path)) => {
        let Some(request) = file_request else {
          return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected file response",
          );
        };
        match ServeFile::new(path).try_call(request).await {
          Ok(response) => response.into_response(),
          Err(_) => error(StatusCode::NOT_FOUND, "unable to stream file"),
        }
      }
      Ok(Reply::Empty) => StatusCode::NO_CONTENT.into_response(),
      Err(_) if self.remote => error(StatusCode::BAD_REQUEST, "command failed"),
      Err(message) => error(StatusCode::BAD_REQUEST, &message),
    }
  }
}

/// Runs on the caller's Tokio runtime. The port in the config must be the listener's actual
/// port, including when the host requested an ephemeral port.
pub async fn serve<F, Fut>(
  listener: TcpListener,
  config: Config,
  handler: F,
  shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()>
where
  F: Fn(Request) -> Fut + Send + Sync + 'static,
  Fut: Future<Output = Result<Reply, String>> + Send + 'static,
{
  config.verify(&listener)?;
  listener.set_nonblocking(true)?;
  let listener = tokio::net::TcpListener::from_std(listener)?;
  let handler: Handler = Arc::new(move |request| Box::pin(handler(request)));
  let router = Router::new()
    .route("/", get(access::remote_page))
    .route("/web-url/", get(access::web_url))
    .route("/cast/{token}", get(access::cast).options(access::cast))
    .route("/running/", get(running).post(running).options(running))
    .route("/state/", get(state))
    .route("/status/", get(state))
    .route(
      "/update-playback/",
      get(async |Extension(c): Extension<Client>| c.send(Request::UpdatePlayback).await),
    )
    .route(
      "/exit/",
      post(async |Extension(c): Extension<Client>| c.send(Request::Exit).await),
    )
    .route("/action/{command}", post(action))
    .route("/play/", post(play))
    .route("/change-setting/", post(change_setting))
    .route(
      "/refresh-devices/",
      get(async |Extension(c): Extension<Client>| c.send(Request::RefreshDevices).await),
    )
    .route(
      "/rescan-library/",
      get(async |Extension(c): Extension<Client>| c.send(Request::RescanLibrary).await),
    )
    .route("/devices/", get(devices))
    .route(
      "/change-device/{id}",
      post(
        async |Extension(c): Extension<Client>, Path(id): Path<String>| {
          c.send(Request::ChangeDevice(id)).await
        },
      ),
    )
    .route(
      "/timer/",
      get(async |Extension(c): Extension<Client>| c.send(Request::GetTimer).await).post(
        async |Extension(c): Extension<Client>, body: String| c.send(Request::SetTimer(body)).await,
      ),
    )
    .route(
      "/album-art/",
      get(async |Extension(c): Extension<Client>| c.send(Request::AlbumArt).await),
    )
    .route("/file/", get(file))
    .route("/file", get(file))
    .route("/modify-queue/", post(modify_queue))
    .route(
      "/metadata/",
      get(metadata)
        .post(set_metadata)
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
    )
    .route("/metadata/search-artwork/", get(search_artwork))
    .layer(middleware::from_fn_with_state(
      (config.clone(), handler),
      access::authorize,
    ))
    .with_state(config);

  axum::serve(
    listener,
    router.into_make_service_with_connect_info::<SocketAddr>(),
  )
  .with_graceful_shutdown(shutdown)
  .await
}

async fn running() -> &'static str {
  "true"
}

async fn state(Extension(c): Extension<Client>) -> Response {
  c.send(Request::State).await
}

#[derive(Deserialize)]
struct ActionQuery {
  position: Option<f64>,
  times: Option<usize>,
  ignore_timestamps: Option<String>,
}

async fn action(
  Extension(c): Extension<Client>,
  Path(command): Path<String>,
  Query(q): Query<ActionQuery>,
) -> Response {
  let times = q.times.unwrap_or(1);
  let ignore_timestamps = q.ignore_timestamps.is_some();
  let action = match command.as_str() {
    "play" => Action::Play,
    "pause" => Action::Pause,
    "stop" => Action::Stop,
    "activate" => Action::Activate,
    "next" => Action::Next {
      times,
      ignore_timestamps,
    },
    "prev" => Action::Prev {
      times,
      ignore_timestamps,
    },
    "seek" => match q.position {
      Some(seconds) if seconds.is_finite() => Action::Seek(seconds.max(0.0)),
      _ => return error(StatusCode::BAD_REQUEST, "invalid position"),
    },
    "repeat" => Action::Repeat,
    "shuffle" => Action::Shuffle,
    _ => return error(StatusCode::NOT_FOUND, "unknown action"),
  };
  c.send(Request::Action(action)).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Play {
  uris: Vec<String>,
  uri: Option<String>,
  queue: bool,
  play_next: bool,
  device: Option<String>,
}

async fn play(Extension(c): Extension<Client>, Json(mut play): Json<Play>) -> Response {
  if play.uris.is_empty() {
    play.uris.extend(play.uri);
  }
  c.send(Request::Play {
    uris: play.uris,
    queue: play.queue,
    play_next: play.play_next,
    device: play.device,
  })
  .await
}

#[derive(Deserialize)]
struct Setting {
  setting_name: String,
  value: Value,
}

async fn change_setting(Extension(c): Extension<Client>, Json(s): Json<Setting>) -> Response {
  c.send(Request::ChangeSetting {
    name: s.setting_name,
    value: s.value,
  })
  .await
}

#[derive(Deserialize)]
struct Devices {
  friendly: Option<String>,
}

async fn devices(Extension(c): Extension<Client>, Query(q): Query<Devices>) -> Response {
  c.send(Request::Devices {
    friendly: q.friendly.is_some(),
  })
  .await
}

#[derive(Deserialize)]
struct FileQuery {
  path: String,
  #[serde(default)]
  thumbnail_only: bool,
}

async fn file(
  Extension(c): Extension<Client>,
  Query(q): Query<FileQuery>,
  request: HttpRequest,
) -> Response {
  let thumbnail = q.thumbnail_only || q.path == "DEFAULT_ART";
  c.dispatch(
    Request::File {
      path: q.path,
      thumbnail,
    },
    Some(request),
  )
  .await
}

#[derive(Deserialize)]
struct QueueEdit {
  action: QueueAction,
  indices: Option<Vec<usize>>,
}

async fn modify_queue(Extension(c): Extension<Client>, Json(edit): Json<QueueEdit>) -> Response {
  let indices = match edit.indices {
    Some(indices) => indices,
    None if edit.action == QueueAction::Clear => vec![],
    _ => return error(StatusCode::BAD_REQUEST, "indices required"),
  };
  c.send(Request::ModifyQueue {
    action: edit.action,
    indices,
  })
  .await
}

async fn metadata(Extension(c): Extension<Client>, Query(q): Query<FileQuery>) -> Response {
  c.send(Request::Metadata(q.path)).await
}

async fn set_metadata(Extension(c): Extension<Client>, Json(value): Json<Value>) -> Response {
  if !value["path"].is_string() {
    return error(StatusCode::BAD_REQUEST, "path required");
  }
  c.send(Request::SetMetadata(value)).await
}

#[derive(Deserialize)]
struct ArtworkQuery {
  title: String,
  #[serde(default)]
  artist: String,
}

async fn search_artwork(
  Extension(c): Extension<Client>,
  Query(q): Query<ArtworkQuery>,
) -> Response {
  c.send(Request::SearchArtwork {
    title: q.title,
    artist: q.artist,
  })
  .await
}
