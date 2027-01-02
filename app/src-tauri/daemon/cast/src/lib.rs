//! Cast support for the in-process Music Caster daemon.
//!
//! Only construct a [`Cast`] in experimental mode. Discovery starts on construction,
//! but selecting a device never interrupts its current session. The receiver is
//! launched on load. Commands enqueue work, so callers must check [`Status::error`]
//! for asynchronous failures. Times are seconds and volume is a percentage.

mod discovery;
mod playback;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::thread;

use discovery::Discovery;
use playback::{Command, Request, Session};
use tokio::sync::mpsc;

#[derive(Clone, Debug, Default)]
pub struct Status {
  pub position: f64,
  pub duration: Option<f64>,
  pub paused: bool,
  pub finished: bool,
  pub volume: Option<f64>,
  pub loading: bool,
  pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct Metadata {
  pub live: bool,
  pub title: String,
  pub artist: String,
  pub album: String,
  pub artwork_url: Option<String>,
}

#[derive(Default)]
struct Output {
  selected: Option<String>,
  session: Option<Session>,
}

pub struct Cast {
  discovery: Discovery,
  output: Mutex<Output>,
  loads: Option<mpsc::Sender<Request>>,
  worker: Option<thread::JoinHandle<()>>,
}

impl Cast {
  pub fn new() -> Result<Self, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .map_err(|e| e.to_string())?;
    let (discovery, browse) = Discovery::new()?;
    let (loads, mut requests) = mpsc::channel::<Request>(16);
    let worker = thread::Builder::new()
      .name("Music Caster Cast".into())
      .spawn(move || {
        runtime.block_on(async move {
          tokio::spawn(browse);
          // Finish disconnecting from the previous session before loading another.
          while let Some(request) = requests.recv().await {
            request.run().await;
          }
        });
      })
      .map_err(|e| e.to_string())?;
    Ok(Self {
      discovery,
      output: Mutex::default(),
      loads: Some(loads),
      worker: Some(worker),
    })
  }

  /// Stable, hyphenated Cast UUIDs as used in Python's settings.json. The
  /// daemon adds its own local device entry.
  pub fn devices(&self) -> BTreeMap<String, String> {
    self.discovery.devices()
  }

  pub fn refresh(&self) -> Result<(), String> {
    self.discovery.refresh()
  }

  /// Select a discovered receiver or "0" for local output. Caller reloads
  /// the track with its previous position and pause state after switching.
  pub fn select(&self, id: &str) -> Result<(), String> {
    let receiver = match id {
      "0" => None,
      _ => {
        self.discovery.address(id)?;
        Some(id.to_owned())
      }
    };
    let mut output = self.output.lock().unwrap();
    if output.selected != receiver {
      output.session = None;
      output.selected = receiver;
    }
    Ok(())
  }

  pub fn load(
    &self,
    url: &str,
    mime: &str,
    position: f64,
    paused: bool,
    volume: f64,
  ) -> Result<(), String> {
    self.load_with_metadata(url, mime, position, paused, volume, Metadata::default())
  }

  /// Both URLs must be reachable from the receiver. Use a media-only link
  /// for a local file, never the daemon's general control credential.
  pub fn load_with_metadata(
    &self,
    url: &str,
    mime: &str,
    position: f64,
    paused: bool,
    volume: f64,
    metadata: Metadata,
  ) -> Result<(), String> {
    let mut output = self.output.lock().unwrap();
    let id = output
      .selected
      .as_deref()
      .ok_or("No Cast receiver selected")?;
    let address = self.discovery.address(id)?;
    let (session, request) =
      Session::prepare(address, url, mime, position, paused, volume, metadata)?;
    self
      .loads
      .as_ref()
      .unwrap()
      .try_send(request)
      .map_err(|e| e.to_string())?;
    output.session = Some(session);
    Ok(())
  }

  fn send(&self, command: Command) -> Result<(), String> {
    let output = self.output.lock().unwrap();
    output
      .session
      .as_ref()
      .ok_or("No Cast session")?
      .send(command)
  }

  pub fn play(&self) -> Result<(), String> {
    self.send(Command::Play)
  }

  pub fn pause(&self) -> Result<(), String> {
    self.send(Command::Pause)
  }

  pub fn seek(&self, position: f64) -> Result<(), String> {
    self.send(Command::Seek(playback::seconds(position)?))
  }

  pub fn set_volume(&self, volume: f64) -> Result<(), String> {
    self.send(Command::Volume(playback::level(volume)?))
  }

  pub fn stop(&self) -> Result<(), String> {
    // Dropping the session cancels pending loads as well as active playback.
    self.output.lock().unwrap().session = None;
    Ok(())
  }

  pub fn status(&self) -> Status {
    let output = self.output.lock().unwrap();
    output
      .session
      .as_ref()
      .map(Session::status)
      .unwrap_or_default()
  }
}

impl Drop for Cast {
  fn drop(&mut self) {
    let _ = self.stop();
    self.loads.take();
    if let Some(worker) = self.worker.take() {
      let _ = worker.join();
    }
  }
}
