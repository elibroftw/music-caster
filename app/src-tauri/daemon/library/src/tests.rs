use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::fs;

const PNG: &str =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

// 1 second of unsigned 8-bit mono PCM silence at 8 kHz.
fn wav(dir: &Path) -> String {
  let path = dir.join("Silence #1.WAV");
  let mut data = b"RIFF".to_vec();
  data.extend(8036u32.to_le_bytes());
  data.extend(b"WAVEfmt ");
  data.extend(16u32.to_le_bytes());
  data.extend([1, 0, 1, 0]);
  data.extend(8000u32.to_le_bytes());
  data.extend(8000u32.to_le_bytes());
  data.extend([1, 0, 8, 0]);
  data.extend(b"data");
  data.extend(8000u32.to_le_bytes());
  data.extend([128; 8000]);
  fs::write(&path, data).unwrap();
  path.to_str().unwrap().to_owned()
}

async fn db(dir: &Path) -> std::path::PathBuf {
  let db = dir.join("library.db");
  fs::File::create(&db).unwrap();
  let mut conn = connect(&db).await.unwrap();
  for migration in [
    include_str!("../../../migrations/0000_initial.sql"),
    include_str!("../../../migrations/0001_add_genre.sql"),
    include_str!("../../../migrations/0002_add_bpm.sql"),
  ] {
    sqlx::raw_sql(migration).execute(&mut conn).await.unwrap();
  }
  db
}

#[tokio::test]
async fn index_uses_app_migrations_and_skips_invalid_files() {
  let dir = tempfile::tempdir().unwrap();
  let path = wav(dir.path());
  let db = db(dir.path()).await;
  let bad = dir.path().join("bad.mp3");
  fs::write(&bad, b"not real audio").unwrap();
  let rows = index(
    &db,
    vec![
      path.clone(),
      "missing".into(),
      bad.to_string_lossy().into_owned(),
    ],
  )
  .await
  .unwrap();
  assert_eq!(rows.len(), 1);
  let row = &rows[&normalized(&path)];
  assert_eq!(row["length"], 1.0);
  assert!(row["track_number"].is_null() && row["bpm"].is_null());
  assert_eq!(row["sort_key"], "silence #1");
  let mut conn = connect(&db).await.unwrap();
  let track: i64 = sqlx::query_scalar("SELECT track_number FROM file_metadata")
    .fetch_one(&mut conn)
    .await
    .unwrap();
  assert_eq!(track, 1);
}

#[tokio::test]
async fn edit_round_trips_tags_and_updates_the_same_row() {
  let dir = tempfile::tempdir().unwrap();
  let path = wav(dir.path());
  let db = db(dir.path()).await;
  let data = json!({
    "path": path, "title": "静", "artist": "Artist", "album": "Album", "genre": "Field",
    "track_number": "2/12", "bpm": 125.5, "explicit": true, "art": PNG,
  });
  let m = edit(&db, data).await.unwrap();
  assert_eq!(m["title"], "静");
  assert_eq!(m["artist"], "Artist");
  assert_eq!(m["album"], "Album");
  assert_eq!(m["genre"], "Field");
  assert_eq!(m["track_number"], "2");
  assert_eq!(m["track_total"], "12");
  assert_eq!(m["explicit"], true);
  assert_eq!(m["art"], PNG);
  assert_eq!(m["mime"], "image/png");
  assert!(read(&path, false).unwrap()["art"].is_null());
  let updated = edit(&db, json!({"path": path, "title": "Edited"}))
    .await
    .unwrap();
  assert_eq!(updated["bpm"], 125.5);
  assert_eq!(updated["art"], PNG);
  let mut conn = connect(&db).await.unwrap();
  let stored: Vec<(String, String, f64, i64)> =
    sqlx::query_as("SELECT file_path, title, bpm, track_number FROM file_metadata")
      .fetch_all(&mut conn)
      .await
      .unwrap();
  assert_eq!(stored, vec![(normalized(&path), "Edited".into(), 125.5, 2)]);
  let cleared = edit(
    &db,
    json!({"path":path, "bpm": null, "explicit":false, "remove_art":true}),
  )
  .await
  .unwrap();
  assert_eq!(cleared["explicit"], false);
  assert!(cleared["art"].is_null() && cleared["bpm"].is_null());
  assert_eq!(cleared["length"], 1.0);
}

#[test]
fn cover_override_is_opt_in() {
  let dir = tempfile::tempdir().unwrap();
  let path = wav(dir.path());
  let bytes = STANDARD.decode(PNG).unwrap();
  fs::write(dir.path().join("cover.png"), &bytes).unwrap();
  assert!(cover(&path, false).unwrap().is_none());
  assert_eq!(
    cover(&path, true).unwrap(),
    Some(("image/png".into(), bytes))
  );
  assert!(!is_audio(dir.path().join("cover.png").to_str().unwrap()));
  assert!(cover("missing.mp3", true).is_err());
}

#[test]
fn malformed_edits_never_change_the_original() {
  let dir = tempfile::tempdir().unwrap();
  let path = wav(dir.path());
  let original = fs::read(&path).unwrap();
  for change in [
    json!({"bpm": -1}),
    json!({"bpm": "NaN"}),
    json!({"track_number":"2//2"}),
    json!({"art": "invalid!"}),
    json!({"art": "dGVzdA=="}),
    json!({"artist":42}),
  ] {
    assert!(tags::edit_file(&path, &change).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
  }
}

#[test]
#[ignore = "requires ffmpeg on PATH to encode the generated silence"]
fn round_trip_other_containers() {
  let dir = tempfile::tempdir().unwrap();
  let input = wav(dir.path());
  for extension in ["mp3", "flac", "ogg", "opus", "m4a", "aiff", "aac"] {
    let path = dir.path().join(format!("silence.{extension}"));
    let status = std::process::Command::new("ffmpeg")
      .args(["-loglevel", "error", "-i", &input, "-ar", "48000"])
      .arg(&path)
      .status()
      .unwrap();
    assert!(status.success(), "{extension}");
    let path = path.to_str().unwrap();
    let updated = tags::edit_file(
      path,
      &json!({
        "title":"Title", "artist":"Artist", "album":"Album", "genre":"Field",
        "track_number":"2/8", "explicit":true, "art": PNG, "bpm": 120,
      }),
    )
    .unwrap_or_else(|e| panic!("{extension}: {e}"));
    assert_eq!(updated["title"], "Title", "{extension}");
    assert_eq!(updated["artist"], "Artist", "{extension}");
    assert_eq!(updated["track_number"], "2", "{extension}");
    assert_eq!(updated["track_total"], "8", "{extension}");
    assert_eq!(updated["explicit"], true, "{extension}");
    assert_eq!(updated["bpm"], 120.0, "{extension}");
    assert_eq!(updated["art"], PNG, "{extension}");
    let cleared = tags::edit_file(path, &json!({"bpm":null, "remove_art":true})).unwrap();
    assert!(
      cleared["art"].is_null() && cleared["bpm"].is_null(),
      "{extension}"
    );
    assert_eq!(cleared["title"], "Title", "{extension}");
  }
}
