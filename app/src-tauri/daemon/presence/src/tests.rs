use super::*;
use discord_rich_presence::error::Error;
use serde_json::{Value, json};

struct Fake {
  events: mpsc::Sender<Value>,
  missing: bool,
}

impl DiscordIpc for Fake {
  fn get_client_id(&self) -> &str {
    CLIENT_ID
  }

  fn connect_ipc(&mut self) -> Result<(), Error> {
    self.events.send(json!("connect")).unwrap();
    if std::mem::take(&mut self.missing) {
      Err(Error::IPCConnectionFailed)
    } else {
      Ok(())
    }
  }

  fn send_handshake(&mut self) -> Result<(), Error> {
    Ok(())
  }

  fn set_activity(&mut self, data: Activity<'_>) -> Result<(), Error> {
    self.events.send(json!(data)).unwrap();
    Ok(())
  }

  fn clear_activity(&mut self) -> Result<(), Error> {
    self.events.send(json!("clear")).unwrap();
    Ok(())
  }

  fn close(&mut self) -> Result<(), Error> {
    self.events.send(json!("close")).unwrap();
    Ok(())
  }

  fn write(&mut self, _: &[u8]) -> Result<(), Error> {
    unreachable!()
  }

  fn read(&mut self, _: &mut [u8]) -> Result<(), Error> {
    unreachable!()
  }
}

fn fixture(missing: bool) -> (Presence, mpsc::Receiver<Value>) {
  let (events, rx) = mpsc::channel();
  let presence = Presence::spawn(Fake { events, missing }, Duration::from_millis(10)).unwrap();
  (presence, rx)
}

fn next(rx: &mpsc::Receiver<Value>) -> Value {
  rx.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn no_ipc_when_idle_or_missing_title() {
  let (presence, rx) = fixture(false);
  presence.clear();
  presence.update("", "Artist", false);
  presence.update("https://local.test/file?token=test", "", false);
  presence.update(r"C:\Music\track.mp3", "", false);
  presence.update("/home/listener/music/track", "", false);
  presence.update("folder/track.mp3", "", false);
  drop(presence);
  assert_eq!(
    rx.recv_timeout(Duration::from_secs(5)),
    Err(mpsc::RecvTimeoutError::Disconnected)
  );
}

#[test]
fn ordinary_punctuation_is_not_a_path() {
  for tag in ["A/B", "Track #1", "What now?"] {
    assert_eq!(display_tag(tag), Some(tag));
  }
}

#[test]
fn pause_stop_and_duplicate_polls() {
  let (presence, rx) = fixture(false);
  presence.update("Track", "Artist", false);
  assert_eq!(next(&rx), "connect");
  let playing = next(&rx);
  assert_eq!(playing["details"], "Track");
  assert_eq!(playing["state"], "By: Artist");
  assert_eq!(playing["assets"]["large_text"], "Listening");
  presence.update("Track", "Artist", false);
  presence.update("Track", "Artist", true);
  assert_eq!(next(&rx)["assets"]["large_text"], "Paused");
  presence.clear();
  assert_eq!(next(&rx), "clear");
  assert_eq!(next(&rx), "close");
}

#[test]
fn reconnect_after_absence_and_clear_on_drop() {
  let (presence, rx) = fixture(true);
  presence.update(&"音".repeat(55), "https://private.test", true);
  assert_eq!(next(&rx), "connect");
  assert_eq!(next(&rx), "connect");
  let track = next(&rx);
  assert_eq!(track["details"], "音".repeat(40));
  assert_eq!(track["state"], "Paused");
  drop(presence);
  assert_eq!(next(&rx), "clear");
  assert_eq!(next(&rx), "close");
}
