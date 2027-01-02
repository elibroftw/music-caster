use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};
use url::Url;

pub(super) fn matches(url: &Url) -> bool {
  let Some(host) = url.domain() else {
    return false;
  };
  [
    "youtube.com",
    "youtu.be",
    "soundcloud.com",
    "twitch.tv",
    "vimeo.com",
    "bandcamp.com",
  ]
  .iter()
  .any(|domain| host == *domain || host.strip_suffix(domain).is_some_and(|s| s.ends_with('.')))
}

fn command(url: &Url) -> Command {
  let mut cmd = Command::new("yt-dlp");
  // No shell, user configuration, plugins, playlist traversal or file output.
  // Prefer formats supported by both Symphonia and the default Cast receiver.
  cmd.args([
    "--ignore-config", "--no-plugin-dirs", "--no-cache-dir", "--simulate", "--skip-download",
    "--no-playlist", "--playlist-items", "1", "--dump-single-json",
    "--socket-timeout", "5", "--retries", "0",
    "--format", "bestaudio[ext=m4a][protocol=https]/bestaudio[ext=mp3][protocol=https]/bestaudio[ext=aac][protocol=https]/best[ext=mp4][protocol=https]",
    "--", url.as_str(),
  ])
    .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
  #[cfg(windows)]
  cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
  cmd
}

pub(super) fn resolve(url: &Url) -> Result<Value, String> {
  if tokio::runtime::Handle::try_current().is_ok() {
    return Err("Provider resolution requires a blocking player thread".into());
  }
  tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()
    .map_err(|e| e.to_string())?
    .block_on(async {
      tokio::time::timeout(Duration::from_secs(12), lookup(url))
        .await
        .map_err(|_| "Provider lookup timed out")?
    })
}

async fn lookup(url: &Url) -> Result<Value, String> {
  const LIMIT: u64 = 8 * 1024 * 1024;
  let mut child = command(url)
    .spawn()
    .map_err(|e| format!("Provider pages require yt-dlp on PATH: {e}"))?;
  let mut bytes = Vec::new();
  child
    .stdout
    .take()
    .ok_or("No provider output")?
    .take(LIMIT + 1)
    .read_to_end(&mut bytes)
    .await
    .map_err(|e| e.to_string())?;
  if bytes.len() as u64 > LIMIT {
    return Err("Provider metadata too large".into());
  }
  if !child.wait().await.map_err(|e| e.to_string())?.success() {
    return Err("Provider did not return a compatible stream".into());
  }
  let info = serde_json::from_slice(&bytes).map_err(|_| "Invalid provider metadata")?;
  metadata(url, &info)
}

fn metadata(src: &Url, info: &Value) -> Result<Value, String> {
  let audio = info["url"]
    .as_str()
    .filter(|s| super::http(s).is_some())
    .ok_or("Expected a single HTTP(S) media URL")?;
  let timestamps: Vec<f64> = info["chapters"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|chapter| chapter["start_time"].as_f64())
    .collect();
  Ok(json!({
    "src": src.as_str(), "audio_url": audio, "ext": info["ext"],
    "title": info["track"].as_str().or(info["title"].as_str()),
    "artist": info["artist"].as_str().or(info["uploader"].as_str()),
    "album": info["album"].as_str().or(info["extractor_key"].as_str()),
    "length": info["duration"].as_f64(),
    "album_cover_url": info["thumbnail"].as_str().filter(|s| super::http(s).is_some()),
    "timestamps": timestamps,
  }))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn known_hosts_only_and_url_is_one_argument() {
    let url = Url::parse("https://music.youtube.com/watch?v=test&list=one").unwrap();
    assert!(matches(&url));
    for other in [
      "https://notyoutube.com",
      "https://youtube.com.invalid",
      "https://example.org/youtube.com",
    ] {
      assert!(!matches(&Url::parse(other).unwrap()));
    }
    let cmd = command(&url);
    let args: Vec<_> = cmd.as_std().get_args().collect();
    assert_eq!(args[args.len() - 2], "--");
    assert_eq!(args[args.len() - 1], url.as_str());
    assert!(args.iter().any(|arg| *arg == "--simulate"));
    assert!(args.iter().any(|arg| *arg == "--ignore-config"));
  }

  #[test]
  fn provider_metadata_stays_separate_from_queue_identity() {
    let src = Url::parse("https://soundcloud.com/artist/track").unwrap();
    let info = json!({
      "url": "https://example.org/audio.m4a?token=temporary",
      "title":"Demo", "uploader":"Tester", "extractor_key":"SoundCloud",
      "duration":90, "thumbnail":"file:///invalid.png",
      "chapters":[{"start_time":0}, {"start_time":30.5}]
    });
    let result = metadata(&src, &info).unwrap();
    assert_eq!(result["src"], src.as_str());
    assert_eq!(result["audio_url"], info["url"]);
    assert_eq!(result["artist"], "Tester");
    assert_eq!(result["album"], "SoundCloud");
    assert_eq!(result["length"], 90.0);
    assert!(result["album_cover_url"].is_null());
    assert_eq!(result["timestamps"], json!([0.0, 30.5]));
    assert!(metadata(&src, &json!({"url":"file:///invalid.mp3"})).is_err());
    assert!(metadata(&src, &json!({"entries":[]})).is_err());
  }
}
