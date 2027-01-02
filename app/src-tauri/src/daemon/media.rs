//! File I/O is separate from the transport so thumbnail requests and scans
//! cannot hold up seeking, playback completion or a state poll.
use super::Response;
use base64::{Engine, engine::general_purpose::STANDARD};
use mc_server::Reply;
use serde_json::{Value, json};
use std::{
  collections::HashMap,
  path::{Path, PathBuf},
  sync::{Arc, RwLock},
  time::{Duration, Instant},
};
use tauri_plugin_http::reqwest;

#[derive(Clone)]
pub(super) struct Library {
  db: Arc<PathBuf>,
  folders: Arc<Vec<String>>,
  folder_cover: bool,
  tags: Arc<RwLock<HashMap<String, Value>>>,
  writer: Arc<tokio::sync::Mutex<()>>,
  pub capture: Arc<RwLock<Option<mc_capture::Handle>>>,
  stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl Library {
  pub fn new(database: PathBuf, settings: &Value) -> Self {
    let folders = serde_json::from_value(settings["music_folders"].clone()).unwrap_or_default();
    Self {
      db: Arc::new(database),
      folders: Arc::new(folders),
      folder_cover: settings["folder_cover_override"] != false,
      tags: Default::default(),
      writer: Default::default(),
      capture: Default::default(),
      stopped: Default::default(),
    }
  }

  pub fn tracks(&self) -> Vec<String> {
    mc_sources::expand(&self.folders, &Value::Null)
  }

  pub fn stop(&self) {
    self
      .stopped
      .store(true, std::sync::atomic::Ordering::Release);
  }

  pub fn stopped(&self) -> bool {
    self.stopped.load(std::sync::atomic::Ordering::Acquire)
  }

  pub fn rescan(&self) {
    let library = self.clone();
    tauri::async_runtime::spawn_blocking(move || {
      library.index(library.tracks());
    });
  }

  pub fn index(&self, paths: Vec<String>) {
    if paths.is_empty() {
      return;
    }
    let library = self.clone();
    tauri::async_runtime::spawn(async move {
      // Serialize index batches and tag edits. A slow scan cannot overwrite
      // a more recent edit, and an edit need not wait for a complete scan.
      for batch in paths.chunks(100) {
        let _guard = library.writer.lock().await;
        if library.stopped() {
          break;
        }
        match mc_library::index(&library.db, batch.to_vec()).await {
          Ok(entries) => library.tags.write().unwrap().extend(entries),
          Err(e) => {
            log::error!("Library index failed: {e}");
            return;
          }
        }
      }
    });
  }

  pub fn tags(&self, uri: &str) -> Value {
    self
      .tags
      .read()
      .unwrap()
      .get(uri)
      .cloned()
      .unwrap_or_default()
  }

  /// Resolve only the track being loaded. Keep the original URI in the
  /// queue and obtain a fresh playback URL each time a provider is loaded.
  pub fn resolve(&self, uri: &str) -> Result<(String, mc_cast::Metadata), String> {
    let remote = uri.starts_with("https://") || uri.starts_with("http://");
    let mut tags = if remote {
      mc_sources::resolve(uri)?
    } else if uri == mc_sources::SYSTEM_AUDIO {
      json!({"title": uri})
    } else {
      if !mc_library::is_audio(uri) {
        return Err("Invalid audio file".into());
      }
      mc_library::read(uri, false).unwrap_or_default()
    };
    let resolved = tags.get_mut("audio_url").map(Value::take);
    let audio = resolved
      .as_ref()
      .and_then(Value::as_str)
      .unwrap_or(uri)
      .to_owned();
    let metadata = mc_cast::Metadata {
      live: uri == mc_sources::SYSTEM_AUDIO,
      title: title(uri, &tags),
      artist: text(&tags, "artist"),
      album: text(&tags, "album"),
      artwork_url: tags["album_cover_url"].as_str().map(str::to_owned),
    };
    self.tags.write().unwrap().insert(uri.into(), tags);
    Ok((audio, metadata))
  }

  pub async fn metadata(&self, path: String) -> Response {
    tokio::task::spawn_blocking(move || mc_library::read(&path, true))
      .await
      .map_err(|e| e.to_string())?
      .map(Reply::Json)
  }

  pub async fn edit(&self, data: Value) -> Response {
    let path = data["path"].as_str().ok_or("missing path")?;
    let path = if cfg!(windows) {
      path.replace('\\', "/")
    } else {
      path.to_owned()
    };
    let _guard = self.writer.lock().await;
    if self.stopped() {
      return Err("Daemon stopped".into());
    }
    let updated = mc_library::edit(&self.db, data).await?;
    let mut labels = updated.clone();
    labels["art"] = Value::Null;
    self.tags.write().unwrap().insert(path, labels);
    Ok(Reply::Json(updated))
  }

  pub fn stream(&self) -> Response {
    let handle = self
      .capture
      .read()
      .unwrap()
      .clone()
      .ok_or("System audio inactive")?;
    Ok(Reply::Stream {
      mime: "audio/wav".into(),
      body: mc_server::Body::from_stream(handle.stream()),
    })
  }

  pub async fn file(&self, path: String, thumbnail: bool) -> Response {
    let folder_cover = self.folder_cover;
    tokio::task::spawn_blocking(move || {
      if thumbnail && path == "DEFAULT_ART" {
        return Ok(default_art());
      }
      if !mc_library::is_audio(&path) {
        return Err("Invalid audio file".into());
      }
      if thumbnail {
        Ok(cover(&path, folder_cover))
      } else {
        Ok(Reply::File(path.into()))
      }
    })
    .await
    .map_err(|e| e.to_string())?
  }

  pub fn album_art(&self, uri: Option<&str>) -> Reply {
    uri
      .filter(|path| mc_library::is_audio(path))
      .map(|path| cover(path, self.folder_cover))
      .unwrap_or_else(default_art)
  }
}

pub fn text(tags: &Value, key: &str) -> String {
  tags[key].as_str().unwrap_or_default().to_owned()
}

pub fn title(uri: &str, tags: &Value) -> String {
  tags["title"]
    .as_str()
    .filter(|t| !t.is_empty())
    .or_else(|| Path::new(uri).file_stem()?.to_str())
    .unwrap_or(uri)
    .to_owned()
}

fn cover(path: &str, folder_cover: bool) -> Reply {
  match mc_library::cover(path, folder_cover) {
    Ok(Some((mime, data))) => Reply::Image { mime, data },
    _ => default_art(),
  }
}

fn default_art() -> Reply {
  Reply::Image {
    mime: "image/png".into(),
    data: include_bytes!("../../../../resources/default.png").to_vec(),
  }
}

/// Use the public recording search and Cover Art Archive instead of
/// extracting a Spotify web session credential from HTML.
pub(super) async fn search_artwork(title: String, artist: String) -> Response {
  if title.trim().is_empty() {
    return Err("Title required".into());
  }
  let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
  let mut query = format!("recording:\"{}\"", quote(&title));
  if !artist.trim().is_empty() {
    query.push_str(&format!(" AND artist:\"{}\"", quote(&artist)));
  }
  let client = reqwest::Client::builder()
    .timeout(Duration::from_secs(6))
    .user_agent("MusicCaster/6 (https://github.com/elibroftw/music-caster)")
    .build()
    .map_err(|e| e.to_string())?;
  static LAST: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);
  let mut last = LAST.lock().await;
  if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
    return Err("Please wait a second before searching again".into());
  }
  *last = Some(Instant::now());
  drop(last);
  let results = client
    .get("https://musicbrainz.org/ws/2/recording/")
    .query(&[("query", query.as_str()), ("fmt", "json"), ("limit", "3")])
    .send()
    .await
    .and_then(reqwest::Response::error_for_status)
    .map_err(|e| e.to_string())?
    .json::<Value>()
    .await
    .map_err(|e| e.to_string())?;
  for id in results["recordings"]
    .as_array()
    .into_iter()
    .flatten()
    .flat_map(|r| r["releases"].as_array().into_iter().flatten())
    .filter_map(|r| r["id"].as_str())
    .take(4)
  {
    let url = format!("https://coverartarchive.org/release/{id}/front-500");
    let Ok(mut image) = client
      .get(url)
      .send()
      .await
      .and_then(reqwest::Response::error_for_status)
    else {
      continue;
    };
    let mime = image
      .headers()
      .get("content-type")
      .and_then(|x| x.to_str().ok())
      .unwrap_or("")
      .to_owned();
    if !matches!(mime.as_str(), "image/jpeg" | "image/png") {
      continue;
    }
    let mut data = Vec::new();
    while let Some(chunk) = image.chunk().await.map_err(|e| e.to_string())? {
      if data.len() + chunk.len() > 8 * 1024 * 1024 {
        return Err("Cover too large".into());
      }
      data.extend_from_slice(&chunk);
    }
    if !data.is_empty() {
      return Ok(Reply::Json(
        json!({"art": STANDARD.encode(data), "mime": mime}),
      ));
    }
  }
  Err("No artwork found".into())
}
