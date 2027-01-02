//! Exercise the real HTTP boundary, including the TCP peer and byte-range service.
//! All requests go to an ephemeral loopback port, including simulated LAN requests.
use mc_server::{Action, Config, QueueAction, Reply, Request, serve};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::{net::TcpListener, time::Duration};
use tokio::sync::{mpsc, oneshot};

struct Server {
  config: Config,
  url: String,
  lan: String,
  client: Client,
  commands: mpsc::UnboundedReceiver<Request>,
  stop: oneshot::Sender<()>,
  task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Server {
  fn start() -> Self {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let lan = "192.0.2.1";
    let config = Config::new("local-key".into(), Some(lan.parse().unwrap()), addr.port());
    let (send, commands) = mpsc::unbounded_channel();
    let (stop, signal) = oneshot::channel();
    let task = tokio::spawn(serve(
      listener,
      config.clone(),
      move |request| {
        let reply = match &request {
          Request::State => {
            Reply::Json(json!({"title":"Demo","queue":["private"],"file_name":"private"}))
          }
          Request::File {
            thumbnail: true, ..
          } => Reply::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3],
          },
          Request::File { path, .. } => Reply::File(path.into()),
          Request::ModifyQueue { .. } => Reply::Empty,
          _ => Reply::Text("true".into()),
        };
        send.send(request).unwrap();
        async move { Ok(reply) }
      },
      async {
        let _ = signal.await;
      },
    ));
    Self {
      config,
      url: format!("http://{addr}"),
      lan: format!("{lan}:{}", addr.port()),
      client: Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap(),
      commands,
      stop,
      task,
    }
  }

  fn get(&self, path: &str) -> reqwest::RequestBuilder {
    self.client.get(format!("{}{path}", self.url))
  }
  fn post(&self, path: &str) -> reqwest::RequestBuilder {
    self.client.post(format!("{}{path}", self.url))
  }
  async fn finish(mut self) {
    self.stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), self.task)
      .await
      .unwrap()
      .unwrap()
      .unwrap();
    assert!(self.commands.try_recv().is_err());
  }
}

#[tokio::test]
async fn tauri_requests_and_shutdown() {
  let mut server = Server::start();
  assert_eq!(
    server
      .get("/running/")
      .send()
      .await
      .unwrap()
      .text()
      .await
      .unwrap(),
    "true"
  );
  server
    .post("/action/next?times=3&ignore_timestamps")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::Action(Action::Next {
      times: 3,
      ignore_timestamps: true
    })
  );
  server
    .post("/play/")
    .header("x-api-key", "local-key")
    .json(&json!({"uri":"song.mp3","play_next":true}))
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::Play {
      uris: vec!["song.mp3".into()],
      queue: false,
      play_next: true,
      device: None
    }
  );
  let clear = || {
    server
      .post("/modify-queue/")
      .json(&json!({"action":"clear"}))
  };
  assert_eq!(
    clear().send().await.unwrap().status(),
    StatusCode::UNAUTHORIZED
  );
  assert_eq!(
    clear()
      .header("x-api-key", "local-key")
      .send()
      .await
      .unwrap()
      .status(),
    StatusCode::NO_CONTENT
  );
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::ModifyQueue {
      action: QueueAction::Clear,
      indices: vec![]
    }
  );
  server.finish().await;
}

#[tokio::test]
async fn metadata_round_trips_null_bpm_and_timer_uses_plain_text() {
  let mut server = Server::start();
  let metadata = json!({"path":"A & B.mp3","bpm":null,"remove_art":true});
  let edit = || server.post("/metadata/").json(&metadata);
  assert_eq!(
    edit().send().await.unwrap().status(),
    StatusCode::UNAUTHORIZED
  );
  edit()
    .header("x-api-key", "local-key")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::SetMetadata(metadata)
  );
  server
    .post("/timer/")
    .header("x-api-key", "local-key")
    .body("1:30 PM")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::SetTimer("1:30 PM".into())
  );
  assert_eq!(
    server
      .post("/action/seek?position=NaN")
      .send()
      .await
      .unwrap()
      .status(),
    StatusCode::BAD_REQUEST
  );
  server.finish().await;
}

#[tokio::test]
async fn desktop_checks_authority_and_browser_context() {
  let mut server = Server::start();
  for (key, value) in [
    ("host", "example.org"),
    ("origin", "https://example.org"),
    ("sec-fetch-site", "cross-site"),
  ] {
    assert_eq!(
      server
        .post("/action/play")
        .header(key, value)
        .send()
        .await
        .unwrap()
        .status(),
      StatusCode::FORBIDDEN
    );
  }
  assert_eq!(
    server
      .get("/file/?path=%5C%5Cnetwork%5Ctrack.mp3&thumbnail_only=true")
      .header("sec-fetch-dest", "image")
      .send()
      .await
      .unwrap()
      .status(),
    StatusCode::FORBIDDEN
  );
  let image = server
    .get("/file/?path=A%20%26%20B.mp3&thumbnail_only=true")
    .header("origin", "https://tauri.localhost")
    .send()
    .await
    .unwrap();
  assert_eq!(image.headers()["content-type"], "image/png");
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::File {
      path: "A & B.mp3".into(),
      thumbnail: true
    }
  );
  server.finish().await;
}

#[tokio::test]
async fn remote_can_control_playback_without_file_access() {
  let mut server = Server::start();
  let web = server
    .get("/web-url/")
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
  let web = Url::parse(web["url"].as_str().unwrap()).unwrap();
  let key = web.query_pairs().next().unwrap().1;
  assert_ne!(key, "local-key");
  assert_eq!(
    server
      .get("/state/")
      .header("host", &server.lan)
      .send()
      .await
      .unwrap()
      .status(),
    StatusCode::FORBIDDEN
  );
  let page = server
    .get(&format!("/?api_key={key}"))
    .header("host", &server.lan)
    .send()
    .await
    .unwrap();
  assert_eq!(page.status(), StatusCode::OK);
  for request in [
    server.get("/file/?path=private"),
    server.post("/play/").json(&json!({"uri":"private"})),
    server
      .post("/change-setting/")
      .json(&json!({"setting_name":"timer_sleep","value":true})),
    server.post("/action/activate"),
    server.post("/exit/"),
    server.get("/web-url/"),
  ] {
    let response = request
      .header("host", &server.lan)
      .header("x-api-key", key.as_ref())
      .send()
      .await
      .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
  }
  let state = server
    .get("/state/")
    .header("host", &server.lan)
    .header("x-api-key", key.as_ref())
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
  assert_eq!(state, json!({"title":"Demo"}));
  assert_eq!(server.commands.try_recv().unwrap(), Request::State);
  server
    .post("/action/play")
    .header("host", &server.lan)
    .header("origin", format!("http://{}", server.lan))
    .header("x-api-key", key.as_ref())
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::Action(Action::Play)
  );
  server.finish().await;
}

#[tokio::test]
async fn cast_grants_are_scoped_revocable_and_support_seeking() {
  let mut server = Server::start();
  let file = tempfile::NamedTempFile::new().unwrap();
  std::fs::write(file.path(), b"0123456789").unwrap();
  let path = file.path().to_str().unwrap();
  let media = Url::parse(&server.config.cast_url(path, false).unwrap()).unwrap();
  let request = |server: &Server| {
    server
      .get(&format!("{}?path=unrelated", media.path()))
      .header("host", &server.lan)
  };
  let response = request(&server)
    .header("Range", "bytes=3-5")
    .send()
    .await
    .unwrap();
  assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
  assert_eq!(response.headers()["content-range"], "bytes 3-5/10");
  assert_eq!(response.text().await.unwrap(), "345");
  assert_eq!(
    server.commands.try_recv().unwrap(),
    Request::File {
      path: path.into(),
      thumbnail: false
    }
  );
  server.config.revoke_media();
  assert_eq!(
    request(&server).send().await.unwrap().status(),
    StatusCode::FORBIDDEN
  );
  server.finish().await;
}

#[tokio::test]
async fn system_audio_requires_an_active_media_grant() {
  let mut server = Server::start();
  let grant = Url::parse(&server.config.cast_url("System Audio", false).unwrap()).unwrap();
  server
    .get("/file/?path=System%20Audio")
    .send()
    .await
    .unwrap();
  assert!(matches!(
    server.commands.try_recv(),
    Ok(Request::File { .. })
  ));
  let request = |server: &Server| server.get(grant.path()).header("host", &server.lan);
  request(&server)
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(server.commands.try_recv().unwrap(), Request::Capture);
  server.config.revoke_media();
  assert_eq!(
    request(&server).send().await.unwrap().status(),
    StatusCode::FORBIDDEN
  );
  server.finish().await;
}
