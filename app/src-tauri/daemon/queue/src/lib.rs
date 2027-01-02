//! Music Caster queue transitions. The owner decides when to start, stop or
//! reload the output, and when to save a snapshot of the three queues.

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// The JSON representation is shared by settings.json and update-playback.json.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
  done: VecDeque<String>,
  music: VecDeque<String>,
  next: VecDeque<String>,
}

impl Queue {
  pub fn current(&self) -> Option<&str> {
    self.music.front().map(String::as_str)
  }

  /// Indices in this iterator are the indices used by /modify-queue/.
  pub fn visible(&self) -> impl Iterator<Item = &str> {
    self
      .done
      .iter()
      .chain(self.music.front())
      .chain(&self.next)
      .chain(self.music.iter().skip(1))
      .map(String::as_str)
  }

  pub fn position(&self) -> usize {
    self.done.len()
  }

  pub fn len(&self) -> usize {
    self.done.len() + self.music.len() + self.next.len()
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  pub fn clear(&mut self) {
    *self = Self::default();
  }

  pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
    self.done.retain(|uri| keep(uri));
    self.music.retain(|uri| keep(uri));
    self.next.retain(|uri| keep(uri));
  }

  /// On explicit play or restore, prefer next-up over replaying the history.
  pub fn ensure_current(&mut self) -> bool {
    if self.music.is_empty() {
      self.promote(true);
    }
    !self.music.is_empty()
  }

  /// A fresh play replaces history and ordinary tracks, keeping explicit
  /// next-up requests. Reversed play-next prepends the batch in its own order.
  pub fn add(&mut self, mut uris: Vec<String>, queue: bool, play_next: bool, settings: &Value) {
    if uris.is_empty() {
      return;
    }
    if settings["shuffle"] == true {
      uris.shuffle(&mut rand::rng());
    } else {
      uris.sort_by_cached_key(|uri| file_key(uri));
    }
    if play_next {
      self.insert_next(uris, settings["reversed_play_next"] == true);
    } else {
      if !queue {
        self.done.clear();
        self.music.clear();
      }
      self.music.extend(uris);
    }
  }

  fn insert_next(&mut self, uris: Vec<String>, reversed: bool) {
    if reversed {
      for uri in uris.into_iter().rev() {
        self.next.push_front(uri);
      }
    } else {
      self.next.extend(uris);
    }
  }

  /// Play-all shuffles only the new library entries.
  pub fn add_library(&mut self, uris: Vec<String>) {
    let mut seen: HashSet<_> = self.visible().collect();
    let mut additions: Vec<_> = uris
      .iter()
      .filter(|uri| seen.insert(uri.as_str()))
      .cloned()
      .collect();
    additions.shuffle(&mut rand::rng());
    self.music.extend(additions);
  }

  /// Explicit next-up requests stay in place through both transitions.
  pub fn shuffle(&mut self, enabled: bool, busy: bool) {
    let current = self.current().map(str::to_owned);
    self.music.append(&mut self.done);
    let tracks = self.music.make_contiguous();
    if enabled {
      let first = usize::from(busy && current.is_some());
      tracks[first..].shuffle(&mut rand::rng());
    } else {
      tracks.sort_by_cached_key(|uri| file_key(uri));
      // Stable sorting keeps the previous current first among identical URIs.
      if let Some(index) = current.and_then(|uri| tracks.iter().position(|s| *s == uri)) {
        self.done.extend(self.music.drain(..index));
      }
    }
  }

  fn promote(&mut self, repeat_all: bool) {
    if let Some(uri) = self.next.pop_front() {
      self.music.push_front(uri);
    }
    if self.music.is_empty() && repeat_all {
      std::mem::swap(&mut self.music, &mut self.done);
    }
  }

  fn step(&mut self, repeat_all: bool) {
    if let Some(uri) = self.music.pop_front() {
      self.done.push_back(uri);
    }
    self.promote(repeat_all);
  }

  /// Return whether the owner should load a current track. The caller changes
  /// repeat-one to repeat-all on a manual skip, as in Python's next_track.
  pub fn advance(&mut self, mut times: usize, automatic: bool, settings: &Value) -> bool {
    let repeat = settings["repeat"].as_bool();
    let repeat_all = repeat == Some(false);
    if !(automatic && repeat == Some(true) && self.current().is_some()) {
      while times > 0 && (!self.music.is_empty() || !self.next.is_empty()) {
        self.step(repeat_all);
        times -= 1;
        // After wrapping, the whole queue is in music. Discard complete
        // cycles in constant time even for a very large HTTP times parameter.
        if repeat_all && self.done.is_empty() && self.next.is_empty() {
          times %= self.music.len();
        }
      }
    }
    if automatic && settings["smart_queue"] == true {
      // Every track could exceed the skip threshold with repeat-all enabled.
      for _ in 0..self.len() {
        let Some(uri) = self.current() else { break };
        if settings["skips"][uri].as_u64().unwrap_or_default() <= 5 {
          break;
        }
        self.step(repeat_all);
      }
    }
    self.current().is_some()
  }

  pub fn previous(&mut self, times: usize) -> bool {
    for _ in 0..times {
      let Some(uri) = self.done.pop_back() else {
        break;
      };
      if !self.next.is_empty()
        && let Some(current) = self.music.pop_front()
      {
        self.next.push_front(current);
      }
      self.music.push_front(uri);
    }
    self.current().is_some()
  }

  /// Visit the three deques with their original visible indices. Walk music
  /// after next so deleting its first entry doesn't change the row mapping.
  fn retain_rows(&mut self, mut keep: impl FnMut(usize, &mut String) -> bool) {
    let current = self.done.len();
    let first_next = current + usize::from(!self.music.is_empty());
    let next_len = self.next.len();
    let mut index = 0;
    self.done.retain_mut(|uri| {
      let row = index;
      index += 1;
      keep(row, uri)
    });
    index = first_next;
    self.next.retain_mut(|uri| {
      let row = index;
      index += 1;
      keep(row, uri)
    });
    index = current;
    self.music.retain_mut(|uri| {
      let row = index;
      index += if row == current { next_len + 1 } else { 1 };
      keep(row, uri)
    });
  }

  /// The current and already queued next-up tracks are ineligible. Duplicated
  /// indices count once, while identical URIs on different rows remain distinct.
  pub fn move_next(&mut self, indices: &[usize], reversed: bool) {
    let selected: HashSet<_> = indices.iter().copied().collect();
    let mut moved = Vec::new();
    let fixed =
      self.done.len()..self.done.len() + usize::from(!self.music.is_empty()) + self.next.len();
    self.retain_rows(|row, uri| {
      if fixed.contains(&row) || !selected.contains(&row) {
        return true;
      }
      moved.push(std::mem::take(uri));
      false
    });
    self.insert_next(moved, reversed);
  }

  /// Return true iff the current row was removed. The owner then reloads the
  /// promoted track if it was playing, or stops if the queue was exhausted.
  pub fn remove(&mut self, indices: &[usize], repeat: Option<bool>) -> bool {
    let selected: HashSet<_> = indices.iter().copied().collect();
    let removed = !self.music.is_empty() && selected.contains(&self.done.len());
    self.retain_rows(|row, _| !selected.contains(&row));
    if removed {
      self.promote(repeat == Some(false));
    }
    removed
  }
}

// Python's natural_key_file sorts folded, accent-free file stems and treats
// digits as integers. Comparing significant lengths avoids parsing long track
// numbers, and avoids fractional ordering for leading zeroes.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
  Number(usize, Vec<u8>),
  Text(Vec<u8>),
}

fn file_key(uri: &str) -> Vec<Part> {
  let stem = Path::new(uri)
    .file_stem()
    .and_then(|s| s.to_str())
    .unwrap_or(uri);
  let folded: String = stem
    .to_lowercase()
    .nfkd()
    .filter(|c| !is_combining_mark(*c))
    .collect();
  folded
    .as_bytes()
    .chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit())
    .map(|part| {
      if part[0].is_ascii_digit() {
        let n = part.iter().position(|d| *d != b'0').unwrap_or(part.len());
        Part::Number(part.len() - n, part[n..].to_vec())
      } else {
        Part::Text(part.to_vec())
      }
    })
    .collect()
}

#[cfg(test)]
mod tests;
