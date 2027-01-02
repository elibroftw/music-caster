//! Music Caster's file metadata and shared library index.
//!
//! The host selects the experimental backend and runs SQLite migrations first.
//! Synchronous reads belong on a worker. Indexing and edits offload tag I/O.

mod tags;

use serde_json::Value;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use std::collections::HashMap;
use std::path::Path;
use tokio::task::spawn_blocking;

pub use tags::{cover, is_audio, read};

fn message(e: impl std::fmt::Display) -> String {
  e.to_string()
}

async fn connect(db: &Path) -> Result<SqliteConnection, String> {
  SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(db))
    .await
    .map_err(message)
}

async fn save(conn: &mut SqliteConnection, path: &str, m: &Value) -> Result<(), String> {
  let track = m["track_number"]
    .as_str()
    .and_then(|s| s.parse::<i64>().ok())
    .unwrap_or(1);
  sqlx::query(
    "INSERT INTO file_metadata
       (file_path, title, artist, album, genre, length, explicit, track_number, sort_key, time_modified, bpm)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT(file_path) DO UPDATE SET
       title=excluded.title, artist=excluded.artist, album=excluded.album, genre=excluded.genre,
       length=excluded.length, explicit=excluded.explicit, track_number=excluded.track_number,
       sort_key=excluded.sort_key, time_modified=excluded.time_modified, bpm=excluded.bpm
     WHERE file_metadata.time_modified IS NULL OR file_metadata.time_modified <= excluded.time_modified",
  )
  .bind(path)
  .bind(m["title"].as_str())
  .bind(m["artist"].as_str())
  .bind(m["album"].as_str())
  .bind(m["genre"].as_str())
  .bind(m["length"].as_f64())
  .bind(m["explicit"].as_bool().unwrap_or(false))
  .bind(track)
  .bind(m["sort_key"].as_str())
  .bind(m["time_modified"].as_f64())
  .bind(m["bpm"].as_f64())
  .execute(conn).await.map_err(message)?;
  Ok(())
}

/// Ignore individual missing, corrupt and unsupported files. Read outside the
/// transaction to avoid blocking an edit or the frontend during large scans.
pub async fn index(db: &Path, paths: Vec<String>) -> Result<HashMap<String, Value>, String> {
  let mut conn = connect(db).await?;
  let mut result = HashMap::new();
  for chunk in paths.chunks(64) {
    let batch = chunk.to_vec();
    let rows = spawn_blocking(move || {
      batch
        .into_iter()
        .filter_map(|path| read(&path, false).ok().map(|m| (normalized(&path), m)))
        .collect::<Vec<_>>()
    })
    .await
    .map_err(message)?;
    let mut tx = conn.begin().await.map_err(message)?;
    for (path, m) in rows {
      save(&mut tx, &path, &m).await?;
      result.insert(path, m);
    }
    tx.commit().await.map_err(message)?;
  }
  Ok(result)
}

fn normalized(path: &str) -> String {
  if cfg!(windows) {
    path.replace('\\', "/")
  } else {
    path.to_owned()
  }
}

/// Serialize edits so one HTTP request cannot overwrite another's work.
/// Reject an unavailable database before modifying the original audio file.
pub async fn edit(db: &Path, data: Value) -> Result<Value, String> {
  static EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
  let _guard = EDIT.lock().await;
  let mut conn = connect(db).await?;
  let (path, metadata) = spawn_blocking(move || {
    let path = data["path"].as_str().ok_or("path required")?;
    tags::edit_file(path, &data).map(|m| (normalized(path), m))
  })
  .await
  .map_err(message)??;
  save(&mut conn, &path, &metadata)
    .await
    .map_err(|error| format!("Tags saved, but the library could not be refreshed: {error}"))?;
  Ok(metadata)
}

#[cfg(test)]
mod tests;
