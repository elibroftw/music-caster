//! Optional Discord IPC for Music Caster. Construct only if both
//! experimental_features and discord_rpc are enabled in settings.json.

use discord_rich_presence::{
  DiscordIpc, DiscordIpcClient,
  activity::{Activity, ActivityType, Assets},
};
use std::{
  sync::{Arc, Mutex, mpsc},
  thread,
  time::Duration,
};

const CLIENT_ID: &str = "696092874902863932";

#[derive(Clone, PartialEq)]
struct Track {
  title: String,
  artist: String,
  paused: bool,
}

// Accept display tags only. A provider may fall back to a signed URL or a
// filesystem path when it has no title. Never forward these to Discord.
fn display_tag(tag: &str) -> Option<&str> {
  let tag = tag.trim();
  if tag.is_empty()
    || tag.contains('\\')
    || tag.contains("://")
    || tag.starts_with(['/', '~'])
    || (tag.contains('/') && (tag.contains('.') || tag.matches('/').count() > 1))
    || (tag.contains(['?', '#']) && tag.contains('='))
    || tag.to_ascii_lowercase().starts_with("file:")
    || tag.chars().any(char::is_control)
  {
    return None;
  }
  Some(&tag[..tag.floor_char_boundary(120)])
}

impl Track {
  fn activity(&self) -> Activity<'_> {
    let state = if self.paused { "Paused" } else { "Listening" };
    Activity::new()
      .activity_type(ActivityType::Listening)
      .details(self.title.as_str())
      .state(if self.artist.is_empty() {
        state.to_owned()
      } else {
        format!("By: {}", self.artist)
      })
      .assets(
        Assets::new()
          .large_image("default")
          .large_text(state)
          .small_image("logo")
          .small_text("Music Caster"),
      )
  }
}

/// The player thread never waits on a Discord connection or handshake.
/// One wake-up plus a replaceable snapshot bound the backlog even if IPC stalls.
pub struct Presence {
  desired: Arc<Mutex<Option<Track>>>,
  wake: mpsc::SyncSender<()>,
}

impl Presence {
  pub fn new() -> Result<Self, String> {
    Self::spawn(DiscordIpcClient::new(CLIENT_ID), Duration::from_secs(30))
  }

  fn spawn(mut client: impl DiscordIpc + Send + 'static, retry: Duration) -> Result<Self, String> {
    let (wake, rx) = mpsc::sync_channel(1);
    let desired = Arc::new(Mutex::new(None::<Track>));
    let pending = desired.clone();
    thread::Builder::new()
      .name("Discord presence".into())
      .spawn(move || {
        let mut connected = false;
        let mut retrying = false;
        loop {
          if retrying {
            if let Err(mpsc::RecvTimeoutError::Disconnected) = rx.recv_timeout(retry) {
              break;
            }
          } else if rx.recv().is_err() {
            break;
          }
          retrying = false;
          if !connected && pending.lock().unwrap().is_some() {
            if client.connect().is_err() {
              retrying = true;
              continue;
            }
            connected = true;
          }
          if connected {
            // The user may have stopped playback or disabled presence while
            // the IPC handshake was pending.
            let latest = pending.lock().unwrap().clone();
            if let Some(track) = latest {
              if client.set_activity(track.activity()).is_ok() {
                continue;
              }
              retrying = true;
            } else {
              let _ = client.clear_activity();
            }
            let _ = client.close();
            connected = false;
          }
        }
        if connected {
          let _ = client.clear_activity();
          let _ = client.close();
        }
      })
      .map_err(|e| e.to_string())?;
    Ok(Self { desired, wake })
  }

  /// Pass tagged title and artist, never the URI or a file name fallback.
  pub fn update(&self, title: &str, artist: &str, paused: bool) {
    self.set(display_tag(title).map(|title| Track {
      title: title.into(),
      artist: display_tag(artist).unwrap_or_default().into(),
      paused,
    }));
  }

  pub fn clear(&self) {
    self.set(None);
  }

  fn set(&self, next: Option<Track>) {
    let mut current = self.desired.lock().unwrap();
    if *current != next {
      *current = next;
      let _ = self.wake.try_send(());
    }
  }
}

impl Drop for Presence {
  fn drop(&mut self) {
    self.clear();
  }
}

#[cfg(test)]
mod tests;
