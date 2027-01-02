//! Expand queue entries without network access. Resolve a provider URL only
//! when the experimental player is ready to load it, as media URLs expire.

mod provider;

use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use url::Url;
use walkdir::WalkDir;

pub const SYSTEM_AUDIO: &str = "System Audio";

fn is_audio(path: &Path) -> bool {
  // AUDIO_EXTS in src/meta.py, excluding playlists.
  path
    .extension()
    .and_then(|ext| ext.to_str())
    .is_some_and(|ext| {
      matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp3" | "mp4" | "mpeg" | "m4a" | "flac" | "aac" | "ogg" | "opus" | "wma" | "wav" | "aiff"
      )
    })
}

fn http(uri: &str) -> Option<Url> {
  let url = Url::parse(uri).ok()?;
  (matches!(url.scheme(), "https" | "http") && url.host().is_some()).then_some(url)
}

fn location(path: &Path) -> String {
  let path = path.to_string_lossy();
  if cfg!(windows) {
    path.replace('\\', "/")
  } else {
    path.into_owned()
  }
}

fn linked_dir(meta: &fs::Metadata) -> bool {
  // On Windows a directory junction can point at an ancestor without
  // reporting itself as a symbolic link.
  #[cfg(windows)]
  {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
      return true;
    }
  }
  meta.is_symlink()
}

/// Preserve explicit order and duplicates. Folder scans ignore playlist files
/// so that a saved playlist alongside an album doesn't enqueue that album twice.
pub fn expand(uris: &[String], playlists: &Value) -> Vec<String> {
  let mut expansion = Expansion {
    playlists,
    named: HashSet::new(),
    files: HashSet::new(),
    playlist_budget: 4096,
    entries: Vec::new(),
  };
  for uri in uris {
    expansion.add(uri, None);
  }
  expansion.entries
}

struct Expansion<'a> {
  playlists: &'a Value,
  named: HashSet<String>,
  files: HashSet<PathBuf>,
  // Even acyclic playlists can reference the next playlist repeatedly.
  // Bound the number of expansions without limiting individual track lists.
  playlist_budget: usize,
  entries: Vec<String>,
}

impl Expansion<'_> {
  fn add(&mut self, uri: &str, base: Option<&Path>) {
    if uri.is_empty() || self.named.len() + self.files.len() >= 32 {
      return;
    }
    // An entry from a playlist file is relative to that file. Only settings
    // playlists can refer to other settings playlists or start system audio.
    if base.is_none() {
      if uri
        .replace([' ', '_'], "")
        .eq_ignore_ascii_case("systemaudio")
      {
        self.entries.push(SYSTEM_AUDIO.into());
        return;
      }
      if let Some(items) = self.playlists.get(uri).and_then(Value::as_array) {
        if self.playlist_budget > 0 && self.named.insert(uri.into()) {
          self.playlist_budget -= 1;
          for item in items.iter().filter_map(Value::as_str) {
            self.add(item, None);
          }
          self.named.remove(uri);
        }
        return;
      }
    }

    if let Some(url) = http(uri) {
      // Keep signed query parameters exactly as supplied.
      let entry = if uri.starts_with("http://") || uri.starts_with("https://") {
        uri.to_owned()
      } else {
        url.into()
      };
      self.entries.push(entry);
      return;
    }
    let path = if uri
      .get(..5)
      .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
    {
      let Some(file) = Url::parse(uri).ok().and_then(|url| url.to_file_path().ok()) else {
        return;
      };
      file
    } else {
      base.unwrap_or(Path::new("")).join(uri)
    };
    let Ok(meta) = fs::symlink_metadata(&path) else {
      return;
    };
    if linked_dir(&meta) {
      return;
    }
    let Ok(path) = dunce::canonicalize(&path) else {
      return;
    };
    if meta.is_dir() {
      for file in WalkDir::new(path)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
          !entry.file_type().is_dir() || entry.metadata().is_ok_and(|meta| !linked_dir(&meta))
        })
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && is_audio(entry.path()))
      {
        self.entries.push(location(file.path()));
      }
    } else if meta.is_file() && is_audio(&path) {
      self.entries.push(location(&path));
    } else if meta.is_file()
      && path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("m3u") || s.eq_ignore_ascii_case("m3u8"))
    {
      self.playlist(path);
    }
  }

  fn playlist(&mut self, path: PathBuf) {
    if self.playlist_budget == 0 || !self.files.insert(path.clone()) {
      return;
    }
    self.playlist_budget -= 1;
    // Python ignores directives and reads each non-comment line as a URI.
    // A bound also protects against binary files renamed with a playlist suffix.
    const MAX_BYTES: u64 = 16 * 1024 * 1024;
    if let Ok(file) = fs::File::open(&path) {
      for line in BufReader::new(file.take(MAX_BYTES))
        .lines()
        .map_while(Result::ok)
      {
        let line = line.trim_start_matches('\u{feff}').trim();
        if !line.starts_with('#') {
          self.add(line, path.parent());
        }
      }
    }
    self.files.remove(&path);
  }
}

/// Resolve a single item on the player's blocking worker. Keep the original
/// URI as the queue key, and pass only audio_url to the output device.
pub fn resolve(uri: &str) -> Result<Value, String> {
  let Some(url) = http(uri) else {
    if uri == SYSTEM_AUDIO || (is_audio(Path::new(uri)) && Path::new(uri).is_file()) {
      return Ok(json!({"src": uri, "audio_url": uri}));
    }
    return Err("Invalid audio source".into());
  };
  if provider::matches(&url) && !is_audio(Path::new(url.path())) {
    return provider::resolve(&url);
  }
  let host = url.host_str().unwrap_or_default();
  let title = url
    .path_segments()
    .and_then(|mut segments| segments.next_back())
    .filter(|name| !name.is_empty())
    .unwrap_or(host);
  Ok(json!({
    "src": uri, "audio_url": uri, "title": title, "artist": host,
    "album": url.path().trim_start_matches('/'), "length": null
  }))
}

#[cfg(test)]
mod tests;
