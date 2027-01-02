use super::*;
use crate::api::{PlaybackStatus, PlayerStatus, RepeatMode};
use serde_json::{Value, json};
use tauri_plugin_http::reqwest;

#[test]
fn occupied_port_is_not_reused() {
  let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
  let port = first.local_addr().unwrap().port();
  let next = bind(Ipv4Addr::LOCALHOST, port).unwrap();
  assert_ne!(next.local_addr().unwrap().port(), port);
}

#[test]
fn capture_cannot_be_queued_or_restored_and_opt_out_sticks() {
  let dir = tempfile::tempdir().unwrap();
  let (settings, library) = setup(dir.path());
  let config = Config::new(settings.api_key().into(), None, 2001);
  let mut player = Player::new(settings, config, library.clone());
  for device in [None, Some("stale-receiver".to_owned())] {
    let result = player.handle(Request::Play {
      uris: vec!["system_audio".into()],
      device,
      queue: false,
      play_next: false,
    });
    assert!(matches!(result, Err(e) if e.contains("selected Cast device")));
  }
  assert!(
    player
      .handle(Request::Play {
        uris: vec![mc_sources::SYSTEM_AUDIO.into()],
        device: None,
        queue: true,
        play_next: false,
      })
      .is_err()
  );
  player
    .restore(Some(json!({"queues":{"music":["System Audio"]}})), &[])
    .unwrap();
  let Reply::Json(status) = player.handle(Request::State).unwrap() else {
    panic!()
  };
  assert_eq!(status["queue_length"], 0);
  let path = dir.path().join("settings.json");
  std::fs::write(&path, r#"{"experimental_features":false}"#).unwrap();
  assert!(!player.reload_settings());
  drop(player);
  assert!(library.stopped());
  assert!(ExperimentalSettings::open(&path).unwrap().is_none());
}

fn silence() -> Vec<u8> {
  let mut bytes = b"RIFF".to_vec();
  let n = 8000u32 * 2 * 4;
  bytes.extend((36 + n).to_le_bytes());
  bytes.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
  bytes.extend(8000u32.to_le_bytes());
  bytes.extend(16000u32.to_le_bytes());
  bytes.extend(b"\x02\0\x10\0data");
  bytes.extend(n.to_le_bytes());
  bytes.resize(44 + n as usize, 0);
  bytes
}

fn setup(dir: &Path) -> (ExperimentalSettings, Library) {
  let path = dir.join("settings.json");
  std::fs::write(
    &path,
    json!({
      "experimental_features": true, "persistent_queue": true,
      "api_key": "integration", "volume":0, "scan_folders":false
    })
    .to_string(),
  )
  .unwrap();
  let settings = ExperimentalSettings::open(&path).unwrap().unwrap();
  let library = Library::new(dir.join("music_caster.db"), settings.values());
  (settings, library)
}

#[tokio::test]
async fn desktop_and_server_share_the_player_contract() {
  let dir = tempfile::tempdir().unwrap();
  let (settings, library) = setup(dir.path());
  let listener = bind(Ipv4Addr::LOCALHOST, 0).unwrap();
  let port = listener.local_addr().unwrap().port();
  let url = format!("http://127.0.0.1:{port}");
  let config = Config::new(settings.api_key().into(), None, port);
  let (commands, pending) = mpsc::sync_channel::<Command>(8);
  let (shutdown, signal) = oneshot::channel();
  let server = tokio::spawn(mc_server::serve(
    listener,
    config.clone(),
    {
      let library = library.clone();
      move |cmd| dispatch(cmd, commands.clone(), library.clone())
    },
    async {
      let _ = signal.await;
    },
  ));
  let worker = std::thread::spawn(move || {
    let mut player = Player::new(settings, config, library);
    while let Ok((command, reply)) = pending.recv_timeout(Duration::from_secs(10)) {
      let _ = reply.send(player.handle(command));
    }
  });
  let client = reqwest::Client::builder()
    .no_proxy()
    .timeout(Duration::from_secs(5))
    .build()
    .unwrap();
  let post = |endpoint: &str| {
    client
      .post(format!("{url}/{endpoint}"))
      .header("x-api-key", "integration")
  };
  let state = || client.get(format!("{url}/state/")).send();
  let initial = state().await.unwrap().json::<PlayerStatus>().await.unwrap();
  assert_eq!(initial.status, PlaybackStatus::NotPlaying);
  assert_eq!(
    initial.output_device.as_deref(),
    Some(crate::api::LOCAL_DEVICE_ID)
  );
  assert_eq!(initial.volume, 0.0);

  for endpoint in ["timer/", "play/", "change-setting/"] {
    let response = client
      .post(format!("{url}/{endpoint}"))
      .send()
      .await
      .unwrap();
    assert_eq!(response.status(), 401);
  }
  for uri in [
    "https://example.invalid/b.mp3",
    "https://example.invalid/a.mp3",
  ] {
    let response = post("play/")
      .json(&json!({"uri":uri, "queue":true}))
      .send()
      .await
      .unwrap();
    assert!(response.status().is_success());
  }
  post("action/repeat")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  let queued = state().await.unwrap().json::<PlayerStatus>().await.unwrap();
  assert_eq!(queued.repeat, RepeatMode::All);
  assert_eq!(queued.queue_length, 2);
  assert_eq!(queued.queue[0].0, "https://example.invalid/b.mp3");
  let snapshot = client
    .get(format!("{url}/update-playback/"))
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
  assert!(snapshot.is_null());
  post("modify-queue/")
    .json(&json!({"action":"remove", "indices":[0]}))
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  let edited = state().await.unwrap().json::<PlayerStatus>().await.unwrap();
  assert_eq!(edited.file_name, "https://example.invalid/a.mp3");
  assert_eq!(edited.queue_length, 1);
  let saved = ExperimentalSettings::open(&dir.path().join("settings.json"))
    .unwrap()
    .unwrap();
  assert_eq!(saved.values()["queues"]["music"], json!([edited.file_name]));

  post("timer/")
    .body("5")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  post("timer/")
    .body("cancel")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
  assert_eq!(
    client
      .get(format!("{url}/timer/"))
      .send()
      .await
      .unwrap()
      .text()
      .await
      .unwrap(),
    "0"
  );
  let private = dir.path().join("settings.json");
  for path in [private.to_str().unwrap(), mc_sources::SYSTEM_AUDIO] {
    let response = client
      .get(format!("{url}/file/"))
      .query(&[("path", path)])
      .send()
      .await
      .unwrap();
    assert!(!response.status().is_success());
  }
  let track = dir.path().join("test #1 & more.wav");
  std::fs::write(&track, silence()).unwrap();
  let response = client
    .get(format!("{url}/file/"))
    .query(&[("path", track.to_str().unwrap())])
    .header("Range", "bytes=0-3")
    .send()
    .await
    .unwrap();
  assert_eq!(response.status(), 206);
  assert_eq!(&response.bytes().await.unwrap()[..], b"RIFF");
  let response = client
    .get(format!("{url}/metadata/"))
    .query(&[("path", track.to_str().unwrap())])
    .send()
    .await
    .unwrap();
  assert_eq!(
    response
      .json::<crate::api::TrackMetadata>()
      .await
      .unwrap()
      .length,
    Some(4.0)
  );
  shutdown.send(()).unwrap();
  server.await.unwrap().unwrap();
  worker.join().unwrap();
}

#[test]
#[ignore = "requires an available default audio device"]
fn silent_playback_and_one_shot_update_restore() {
  let dir = tempfile::tempdir().unwrap();
  let track = dir.path().join("silence.wav");
  std::fs::write(&track, silence()).unwrap();
  let (settings, library) = setup(dir.path());
  let config = Config::new(settings.api_key().into(), None, 2001);
  let mut player = Player::new(settings, config, library);
  let snapshot = json!({"queues":{"music":[track], "done":[], "next":[]}, "position":1.5});
  player
    .restore(Some(snapshot), &["unrelated.mp3".into()])
    .unwrap();
  let Reply::Json(active) = player.handle(Request::UpdatePlayback).unwrap() else {
    panic!()
  };
  assert!(active["position"].as_f64().unwrap() >= 1.5);
  assert_eq!(active["queues"]["music"], json!([track]));
  player
    .handle(Request::Action(mc_server::Action::Pause))
    .unwrap();
  assert!(matches!(
    player.handle(Request::UpdatePlayback),
    Ok(Reply::Json(Value::Null))
  ));
  player
    .handle(Request::Action(mc_server::Action::Seek(2.0)))
    .unwrap();
  player
    .handle(Request::Action(mc_server::Action::Play))
    .unwrap();
  player
    .handle(Request::ModifyQueue {
      action: mc_server::QueueAction::Clear,
      indices: Vec::new(),
    })
    .unwrap();
  let Reply::Json(status) = player.handle(Request::State).unwrap() else {
    panic!()
  };
  assert_eq!(status["queue_length"], 0);
  assert_eq!(status["status"], "NOT_PLAYING");
}
