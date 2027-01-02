use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Mutex};
use tauri::{Emitter, Manager, State};
use tauri_plugin_http::reqwest;
use tokio::sync::RwLock;

use crate::{settings::Settings, tray_icon::tray_update};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlaybackStatus {
  /// the daemon spells this "NOT PLAYING" (PlayingStatus.__repr__); without the
  /// alias every poll fails to parse while playback is stopped, so the frontend
  /// never learns the daemon is up and sits on a loading state forever
  #[serde(alias = "NOT PLAYING")]
  NotPlaying,
  Playing,
  Paused,
  NotRunning,
}

impl PlaybackStatus {
  pub fn is_playing(&self) -> bool {
    matches!(self, PlaybackStatus::Playing)
  }

  pub fn is_paused(&self) -> bool {
    matches!(self, PlaybackStatus::Paused)
  }

  pub fn is_not_playing(&self) -> bool {
    matches!(self, PlaybackStatus::NotPlaying)
  }

  pub fn is_busy(&self) -> bool {
    matches!(self, PlaybackStatus::Playing | PlaybackStatus::Paused)
  }
}

/// the daemon stores repeat as None/False/True, and reports it as one of these
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
  #[default]
  Off,
  All,
  One,
}

impl RepeatMode {
  /// value the `repeat` setting expects: null is off, false is all, true is one
  pub fn setting_value(&self) -> serde_json::Value {
    match self {
      RepeatMode::Off => serde_json::Value::Null,
      RepeatMode::All => serde_json::json!(false),
      RepeatMode::One => serde_json::json!(true),
    }
  }
}

pub struct DaemonStatus {
  pub port: u16,
  pub is_running: bool,
  pub api_key: Option<String>,
  pub embedded: bool,
}

impl DaemonStatus {
  pub fn get_base_url(&self) -> String {
    let host = if self.embedded {
      "127.0.0.1"
    } else {
      "localhost"
    };
    format!("http://{host}:{}", self.port)
  }

  fn desktop_post(&self, url: &str) -> Result<reqwest::RequestBuilder, String> {
    if !self.embedded {
      return Ok(reqwest::Client::new().post(url));
    }
    let client = reqwest::Client::builder()
      .no_proxy()
      .redirect(reqwest::redirect::Policy::none())
      .build()
      .map_err(|e| e.to_string())?;
    Ok(client.post(url).header(
      "x-api-key",
      self.api_key.as_deref().ok_or("API key unavailable")?,
    ))
  }
}

pub type DaemonState = RwLock<DaemonStatus>;

impl PlayerStatus {
  pub fn new() -> Self {
    Self {
      status: PlaybackStatus::NotRunning,
      volume: 20.0,
      lang: String::from("en"),
      title: String::from("Nothing Playing"),
      artist: String::from(""),
      album: String::from(""),
      track_position: 0.0,
      track_length: 0.0,
      queue_length: 0,
      queue: Vec::new(),
      queue_position: 0,
      file_name: String::from(""),
      output_device: None,
      shuffle: false,
      repeat: RepeatMode::Off,
    }
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerStatus {
  pub status: PlaybackStatus,
  pub volume: f64,
  pub lang: String,
  pub title: String,
  pub artist: String,
  pub album: String,
  pub track_position: f64,
  pub track_length: f64,
  pub queue_length: i32,
  pub queue: Vec<QueueTrack>,
  pub queue_position: i32,
  pub file_name: String,
  // Only the embedded player publishes a selected receiver with each poll.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub output_device: Option<String>,
  // older daemons do not report these, so fall back to the defaults instead of failing the parse
  #[serde(default)]
  pub shuffle: bool,
  #[serde(default)]
  pub repeat: RepeatMode,
}

/// a queue entry as `[uri, formatted title, length in seconds, track number, album track total]`;
/// the length is null when the track has not been scanned yet, and the track number/total come
/// from the file's tags (null when untagged). older daemons report fewer elements, so each
/// shorter form falls back to nulls for what it lacks
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueueTrack(
  pub String,
  pub String,
  pub Option<f64>,
  pub Option<String>,
  pub Option<String>,
);

impl<'de> Deserialize<'de> for QueueTrack {
  fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
      WithTrackPlace(String, String, Option<f64>, Option<String>, Option<String>),
      WithLength(String, String, Option<f64>),
      Legacy(String, String),
    }
    Ok(match Repr::deserialize(deserializer)? {
      Repr::WithTrackPlace(uri, title, length, number, total) => {
        QueueTrack(uri, title, length, number, total)
      }
      Repr::WithLength(uri, title, length) => QueueTrack(uri, title, length, None, None),
      Repr::Legacy(uri, title) => QueueTrack(uri, title, None, None, None),
    })
  }
}

pub type PlayerState = RwLock<PlayerStatus>;

#[derive(Debug, Serialize, Deserialize)]
pub struct ActionResponse {
  pub message: String,
}

#[tauri::command]
pub async fn api_is_running(state: State<'_, DaemonState>) -> Result<bool, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/running/", state.get_base_url());

  match client.get(&url).send().await {
    Ok(response) => {
      let text = response.text().await.map_err(|e| e.to_string())?;
      Ok(text == "true")
    }
    Err(_) => Ok(false),
  }
}

#[tauri::command]
pub async fn api_activate(state: State<'_, DaemonState>) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/action/activate", state.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

/// the daemon reports the local device with this id, everything else is a cast device uuid
pub const LOCAL_DEVICE_ID: &str = "0";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
  pub id: String,
  pub name: String,
}

/// device list reported by the daemon, cached so the tray menu can be built synchronously
pub type DevicesState = Mutex<Vec<Device>>;

/// GET /devices/ ordered like the daemon orders them: local device first, then cast devices by name
pub async fn fetch_devices(base_url: &str) -> Result<Vec<Device>, String> {
  let client = reqwest::Client::new();
  let url = format!("{}/devices/", base_url);

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;
  let devices = response
    .json::<HashMap<String, String>>()
    .await
    .map_err(|e| e.to_string())?;

  let mut devices: Vec<Device> = devices
    .into_iter()
    .map(|(id, name)| Device { id, name })
    .collect();
  devices.sort_by(
    |a, b| match (a.id == LOCAL_DEVICE_ID, b.id == LOCAL_DEVICE_ID) {
      (true, false) => std::cmp::Ordering::Less,
      (false, true) => std::cmp::Ordering::Greater,
      _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    },
  );
  Ok(devices)
}

#[tauri::command]
pub async fn api_get_devices(
  state: State<'_, DaemonState>,
  friendly: bool,
) -> Result<serde_json::Value, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let endpoint = if friendly {
    "/devices/?friendly=true"
  } else {
    "/devices/"
  };
  let url = format!("{}{}", state.get_base_url(), endpoint);

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<serde_json::Value>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_change_device(
  state: State<'_, DaemonState>,
  device_id: String,
) -> Result<String, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/change-device/{}", state.get_base_url(), device_id);

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response.text().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_play(state: State<'_, DaemonState>) -> Result<ActionResponse, String> {
  let client = reqwest::Client::new();
  let url = format!("{}/action/play", state.read().await.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_pause(state: State<'_, DaemonState>) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/action/pause", state.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_next(
  state: State<'_, DaemonState>,
  times: i32,
  ignore_timestamps: bool,
) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let mut url = format!("{}/action/next?times={}", state.get_base_url(), times);

  if ignore_timestamps {
    url.push_str("&ignore_timestamps");
  }

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_prev(
  state: State<'_, DaemonState>,
  times: i32,
  ignore_timestamps: bool,
) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let mut url = format!("{}/action/prev?times={}", state.get_base_url(), times);

  if ignore_timestamps {
    url.push_str("&ignore_timestamps");
  }

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_seek(
  state: State<'_, DaemonState>,
  position: f64,
) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/action/seek?position={}", state.get_base_url(), position);

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_stop(state: State<'_, DaemonState>) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/action/stop", state.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_toggle_repeat(state: State<'_, DaemonState>) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/action/repeat", state.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_toggle_shuffle(state: State<'_, DaemonState>) -> Result<ActionResponse, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/action/shuffle", state.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<ActionResponse>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_get_state(state: State<'_, DaemonState>) -> Result<PlayerStatus, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/state/", state.get_base_url());

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<PlayerStatus>()
    .await
    .map_err(|e| e.to_string())
}

/// Capture playback immediately before installation, not when the download starts.
/// The separate, version-bound file also works when the Windows installer relaunches
/// the application itself and when persistent queues are disabled.
#[tauri::command]
pub async fn api_prepare_update_playback(
  app: tauri::AppHandle,
  state: State<'_, DaemonState>,
  version: String,
) -> Result<(), String> {
  api_clear_update_playback(app.clone())?;
  let url = format!("{}/update-playback/", state.read().await.get_base_url());
  let response = reqwest::Client::new()
    .get(url)
    .timeout(std::time::Duration::from_secs(3))
    .send()
    .await
    .map_err(|e| e.to_string())?
    .error_for_status()
    .map_err(|e| e.to_string())?;
  let snapshot = response
    .json::<Option<serde_json::Map<String, serde_json::Value>>>()
    .await
    .map_err(|e| e.to_string())?;
  if let Some(mut snapshot) = snapshot {
    snapshot.insert("version".to_string(), serde_json::json!(version));
    let path = crate::sidecar_utils::update_resume_path(&app)?;
    std::fs::write(path, serde_json::Value::Object(snapshot).to_string())
      .map_err(|e| e.to_string())?;
  }
  Ok(())
}

#[tauri::command]
pub fn api_clear_update_playback(app: tauri::AppHandle) -> Result<(), String> {
  match std::fs::remove_file(crate::sidecar_utils::update_resume_path(&app)?) {
    Ok(()) => Ok(()),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(e) => Err(e.to_string()),
  }
}

#[derive(Serialize, Deserialize, Default)]
pub struct PlayUrisOptions {
  #[serde(skip_serializing_if = "Option::is_none")]
  pub uris: Option<Vec<String>>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub uri: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub queue: Option<bool>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub play_next: Option<bool>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub device: Option<String>,
}

#[tauri::command]
pub async fn api_play_uris(
  state: State<'_, DaemonState>,
  options: PlayUrisOptions,
) -> Result<PlayerStatus, String> {
  let state = state.read().await;
  let url = format!("{}/play/", state.get_base_url());

  let response = state
    .desktop_post(&url)?
    .json(&options)
    .send()
    .await
    .map_err(|e| e.to_string())?;

  if !response.status().is_success() {
    return Err(daemon_error(response).await);
  }
  response
    .json::<PlayerStatus>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_exit(state: State<'_, DaemonState>) -> Result<PlayerStatus, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/exit/", state.get_base_url());

  let response = client.post(&url).send().await.map_err(|e| e.to_string())?;

  response
    .json::<PlayerStatus>()
    .await
    .map_err(|e| e.to_string())
}

/// quit the app through the normal run-event path (Ctrl+Shift+Q) so the daemon is shut
/// down and the window closes, instead of the hide-only behaviour of the close button
#[tauri::command]
pub fn api_exit_app(app: tauri::AppHandle) {
  app.exit(0);
}

#[tauri::command]
pub async fn api_change_setting(
  state: State<'_, DaemonState>,
  setting_name: String,
  value: serde_json::Value,
) -> Result<String, String> {
  let state = state.read().await;
  let url = format!("{}/change-setting/", state.get_base_url());

  let mut payload = HashMap::new();
  payload.insert("setting_name", serde_json::Value::String(setting_name));
  payload.insert("value", value);

  let response = state
    .desktop_post(&url)?
    .json(&payload)
    .send()
    .await
    .map_err(|e| e.to_string())?;

  response.text().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_set_volume(state: State<'_, DaemonState>, volume: f64) -> Result<String, String> {
  api_change_setting(state, "volume".to_string(), serde_json::json!(volume)).await
}

#[tauri::command]
pub async fn api_refresh_devices(state: State<'_, DaemonState>) -> Result<String, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/refresh-devices/", state.get_base_url());

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;

  response.text().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_rescan_library(state: State<'_, DaemonState>) -> Result<String, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/rescan-library/", state.get_base_url());

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;

  response.text().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_set_timer(state: State<'_, DaemonState>, value: String) -> Result<String, String> {
  let state = state.read().await;
  let url = format!("{}/timer/", state.get_base_url());

  let response = state
    .desktop_post(&url)?
    .header("Content-Type", "text/plain")
    .body(value)
    .send()
    .await
    .map_err(|e| e.to_string())?;

  if !response.status().is_success() {
    return Err(daemon_error(response).await);
  }
  response.text().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_get_timer(state: State<'_, DaemonState>) -> Result<String, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/timer/", state.get_base_url());

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;

  response.text().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_cancel_timer(state: State<'_, DaemonState>) -> Result<String, String> {
  api_set_timer(state, "cancel".to_string()).await
}

#[tauri::command]
pub async fn api_get_file_url(
  state: State<'_, DaemonState>,
  file_path: String,
  thumbnail_only: bool,
  api_key: Option<String>,
) -> Result<String, ()> {
  let state = state.read().await;
  let mut url = format!("{}/file/?path={}", state.get_base_url(), file_path);

  if thumbnail_only {
    url.push_str("&thumbnail_only=true");
  }

  if let Some(key) = api_key {
    url.push_str(&format!("&api_key={}", key));
  }

  Ok(url)
}

#[tauri::command]
pub async fn api_get_stream_url(
  state: State<'_, DaemonState>,
  file_path: String,
  api_key: Option<String>,
) -> Result<String, ()> {
  let state = state.read().await;
  let mut url = format!("{}/file?path={}", state.get_base_url(), file_path);

  if let Some(key) = api_key {
    url.push_str(&format!("&api_key={}", key));
  }

  Ok(url)
}

#[tauri::command]
pub async fn api_get_album_art_url(state: State<'_, DaemonState>) -> Result<String, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/album-art/", state.get_base_url());

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;
  let bytes = response.bytes().await.map_err(|e| e.to_string())?;

  let base64_image = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes);
  Ok(format!("data:image/png;base64,{}", base64_image))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WebUrl {
  pub url: String,
  pub ip: String,
  pub port: u16,
}

/// LAN URL of the daemon's web GUI, used by the frontend to render a QR code
#[tauri::command]
pub async fn api_get_web_url(state: State<'_, DaemonState>) -> Result<WebUrl, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/web-url/", state.get_base_url());

  let response = client.get(&url).send().await.map_err(|e| e.to_string())?;

  if !response.status().is_success() {
    // the daemon reports 503 when it cannot resolve a LAN address
    let status = response.status();
    let message = response
      .json::<serde_json::Value>()
      .await
      .ok()
      .and_then(|body| body["error"].as_str().map(str::to_string))
      .unwrap_or_else(|| format!("daemon returned {}", status));
    return Err(message);
  }

  response.json::<WebUrl>().await.map_err(|e| e.to_string())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ModifyQueue {
  pub action: ModifyQueueAction,
  pub indices: Vec<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModifyQueueAction {
  NextUp,
  Remove,
  /// empties the whole queue; `indices` is ignored
  Clear,
}

#[tauri::command]
pub async fn api_modify_queue(
  app: tauri::AppHandle,
  state: State<'_, DaemonState>,
  indices: Vec<u64>,
  action: ModifyQueueAction,
) -> Result<(), String> {
  let (api_key, base_url) = {
    let guard = state.read().await;
    (
      guard.api_key.clone().ok_or("API Key not set".to_string())?,
      guard.get_base_url(),
    )
  };
  let client = reqwest::Client::new();
  let url = format!("{}/modify-queue/", base_url);
  let payload = ModifyQueue { action, indices };

  let response = client
    .post(&url)
    .header("x-api-key", api_key)
    .json(&payload)
    .send()
    .await
    .map_err(|e| e.to_string())?;
  if !response.status().is_success() {
    return Err(daemon_error(response).await);
  }
  // the daemon applies the change before responding, so the state is ready to read
  refresh_player_state(&app).await;
  Ok(())
}

/// tag values the metadata editor edits; the daemon reports `art` as base64
/// (null when the file has no embedded artwork)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackMetadata {
  pub title: String,
  pub artist: String,
  pub album: String,
  #[serde(default)]
  pub genre: String,
  #[serde(default)]
  pub bpm: Option<f64>,
  pub track_number: Option<String>,
  pub track_total: Option<String>,
  #[serde(default)]
  pub explicit: bool,
  #[serde(default)]
  pub length: Option<f64>,
  #[serde(default)]
  pub art: Option<String>,
  #[serde(default)]
  pub mime: Option<String>,
}

/// the POST /metadata/ body: `art`+`mime` replace the artwork, `remove_art`
/// strips it, and omitting both leaves the artwork untouched
#[derive(Debug, Serialize, Deserialize)]
pub struct SetMetadataOptions {
  pub path: String,
  pub title: String,
  pub artist: String,
  pub album: String,
  #[serde(default)]
  pub genre: String,
  /// `None` is serialized as null so the daemon can remove an existing BPM tag.
  #[serde(default)]
  pub bpm: Option<f64>,
  #[serde(default)]
  pub track_number: String,
  #[serde(default)]
  pub explicit: bool,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub art: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub mime: Option<String>,
  #[serde(default)]
  pub remove_art: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artwork {
  pub art: String,
  pub mime: String,
}

/// pull the `{"error": ...}` body the daemon attaches to failures, falling back
/// to the status code when the body is missing or malformed
async fn daemon_error(response: reqwest::Response) -> String {
  let status = response.status();
  response
    .json::<serde_json::Value>()
    .await
    .ok()
    .and_then(|body| body["error"].as_str().map(str::to_string))
    .unwrap_or_else(|| format!("daemon returned {}", status))
}

#[tauri::command]
pub async fn api_get_metadata(
  state: State<'_, DaemonState>,
  file_path: String,
) -> Result<TrackMetadata, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/metadata/", state.get_base_url());

  let response = client
    .get(&url)
    .query(&[("path", file_path)])
    .send()
    .await
    .map_err(|e| e.to_string())?;

  if !response.status().is_success() {
    return Err(daemon_error(response).await);
  }

  response
    .json::<TrackMetadata>()
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn api_set_metadata(
  app: tauri::AppHandle,
  state: State<'_, DaemonState>,
  options: SetMetadataOptions,
) -> Result<TrackMetadata, String> {
  let (api_key, base_url) = {
    let guard = state.read().await;
    (
      guard.api_key.clone().ok_or("API Key not set".to_string())?,
      guard.get_base_url(),
    )
  };
  let client = reqwest::Client::new();
  let url = format!("{}/metadata/", base_url);

  let response = client
    .post(&url)
    .header("x-api-key", api_key)
    .json(&options)
    .send()
    .await
    .map_err(|e| e.to_string())?;

  if !response.status().is_success() {
    return Err(daemon_error(response).await);
  }

  let metadata = response
    .json::<TrackMetadata>()
    .await
    .map_err(|e| e.to_string())?;
  // the daemon refreshed its caches before responding, so the now-playing title
  // and queue labels pick up the edit immediately
  refresh_player_state(&app).await;
  Ok(metadata)
}

#[tauri::command]
pub async fn api_search_artwork(
  state: State<'_, DaemonState>,
  title: String,
  artist: String,
) -> Result<Artwork, String> {
  let state = state.read().await;
  let client = reqwest::Client::new();
  let url = format!("{}/metadata/search-artwork/", state.get_base_url());

  let response = client
    .get(&url)
    .query(&[("title", title), ("artist", artist)])
    .send()
    .await
    .map_err(|e| e.to_string())?;

  if !response.status().is_success() {
    return Err(daemon_error(response).await);
  }

  response.json::<Artwork>().await.map_err(|e| e.to_string())
}

/// read an image the user picked with the frontend's file dialog; a command
/// rather than the fs plugin because music libraries live outside fs scopes
#[tauri::command]
pub async fn api_read_artwork(file_path: String) -> Result<Artwork, String> {
  let bytes = tokio::fs::read(&file_path)
    .await
    .map_err(|e| format!("could not read {}: {}", file_path, e))?;
  let extension = std::path::Path::new(&file_path)
    .extension()
    .and_then(|e| e.to_str())
    .unwrap_or_default()
    .to_ascii_lowercase();
  let mime = match extension.as_str() {
    "png" => "image/png",
    "gif" => "image/gif",
    "bmp" => "image/bmp",
    "webp" => "image/webp",
    _ => "image/jpeg",
  };
  let art = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes);
  Ok(Artwork {
    art,
    mime: mime.to_string(),
  })
}

/// cache the daemon's state, refresh the tray when it matters, and notify the frontend
async fn apply_player_state(
  app_handle: &tauri::AppHandle,
  player_state: &PlayerState,
  new_state: PlayerStatus,
) {
  let (state_changed, tray_needs_update) = {
    let current = player_state.read().await;
    (
      *current != new_state,
      current.status != new_state.status
        || current.lang != new_state.lang
        // the Repeat Options check mark follows the daemon's repeat setting
        || current.repeat != new_state.repeat,
    )
  };

  if tray_needs_update {
    tray_update(app_handle.clone(), &new_state);
  }

  if !state_changed {
    log::info!("[Player State] player state has not changed");
    return;
  }

  *player_state.write().await = new_state.clone();
  if let Err(e) = app_handle.emit("playerStateChanged", &new_state) {
    log::error!("[Player State] Failed to emit event: {}", e);
  } else {
    log::info!("[Player State] emitted playerStateChanged event");
  }
}

/// pull the daemon's state once and push it out, so a queue edit shows up
/// immediately instead of waiting for the next poll tick
async fn refresh_player_state(app_handle: &tauri::AppHandle) {
  let (Some(daemon_state), Some(player_state)) = (
    app_handle.try_state::<DaemonState>(),
    app_handle.try_state::<PlayerState>(),
  ) else {
    return;
  };

  let url = format!("{}/state/", daemon_state.read().await.get_base_url());
  let client = reqwest::Client::new();
  let new_state = match client.get(&url).send().await {
    Ok(response) => match response.json::<PlayerStatus>().await {
      Ok(new_state) => new_state,
      Err(e) => {
        log::error!("[Refresh Player State] Failed to parse state: {}", e);
        return;
      }
    },
    Err(e) => {
      log::error!("[Refresh Player State] Failed to fetch state: {}", e);
      return;
    }
  };

  apply_player_state(app_handle, player_state.inner(), new_state).await;
}

pub async fn poll_player_state(app_handle: tauri::AppHandle) {
  let mut interval = tokio::time::interval(tokio::time::Duration::from_millis(250));
  // devices change far less often than playback state, so only poll them every 5s
  const DEVICE_POLL_EVERY: u64 = 10;
  let mut ticks: u64 = 0;

  loop {
    interval.tick().await;
    let poll_devices = ticks % DEVICE_POLL_EVERY == 0;
    ticks = ticks.wrapping_add(1);

    if let Some(daemon_state) = app_handle.try_state::<DaemonState>() {
      if let Some(player_state) = app_handle.try_state::<PlayerState>() {
        let client = reqwest::Client::new();
        let url = format!("{}/state/", daemon_state.read().await.get_base_url());

        let request = client.get(&url);

        match request.send().await {
          Ok(response) => match response.json::<PlayerStatus>().await {
            Ok(new_state) => {
              {
                let mut daemon_state_mut = daemon_state.write().await;
                daemon_state_mut.is_running = true;
                if daemon_state_mut.api_key.is_none() {
                  log::info!("[Player State Poll] first successful poll");
                  let settings = crate::settings::Settings::load(&app_handle);
                  let mut guard = app_handle
                    .state::<Mutex<Settings>>()
                    .inner()
                    .lock()
                    .unwrap();
                  *guard = settings;
                  daemon_state_mut.api_key = Some(guard.api_key.clone());
                }
              };

              if poll_devices {
                crate::tray_icon::refresh_tray_devices(&app_handle).await;
              }

              apply_player_state(&app_handle, player_state.inner(), new_state).await;
            }
            Err(e) => {
              log::error!("[Player State Poll] Failed to parse state: {}", e);
              daemon_state.write().await.is_running = false;
            }
          },
          Err(e) => {
            log::error!("[Player State Poll] Failed to fetch state: {}", e);
            daemon_state.write().await.is_running = false;
          }
        }
      } else {
        log::error!("[Player State Poll] ApiState not found");
        break;
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// the daemon reports "NOT PLAYING" with a space, but the frontend expects NOT_PLAYING
  #[test]
  fn parses_daemon_not_playing_spelling() {
    assert_eq!(
      serde_json::from_str::<PlaybackStatus>("\"NOT PLAYING\"").unwrap(),
      PlaybackStatus::NotPlaying
    );
    assert_eq!(
      serde_json::from_str::<PlaybackStatus>("\"NOT_PLAYING\"").unwrap(),
      PlaybackStatus::NotPlaying
    );
    assert_eq!(
      serde_json::to_string(&PlaybackStatus::NotPlaying).unwrap(),
      "\"NOT_PLAYING\""
    );
  }
}
