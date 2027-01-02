use super::{
  Response,
  media::{Library, text, title},
  output::Output,
};
use crate::api::{PlayerStatus, QueueTrack, RepeatMode};
use mc_platform::{Inhibitor, Timer};
use mc_queue::Queue;
use mc_server::{Action, Config, QueueAction, Reply, Request};
use mc_settings::ExperimentalSettings;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) struct Player {
  settings: ExperimentalSettings,
  queue: Queue,
  output: Output,
  library: Library,
  checkpoint: Instant,
  timer: Timer,
  inhibitor: Inhibitor,
  presence: Option<mc_presence::Presence>,
  last_presence: Option<(String, String, bool)>,
}

impl Player {
  pub fn new(settings: ExperimentalSettings, config: Config, library: Library) -> Self {
    Self {
      output: Output::new(
        config,
        &library,
        settings.values()["sys_audio_delay"]
          .as_f64()
          .unwrap_or_default(),
      ),
      settings,
      queue: Queue::default(),
      library,
      checkpoint: Instant::now(),
      timer: Timer::default(),
      inhibitor: Inhibitor::default(),
      presence: None,
      last_presence: None,
    }
  }

  pub fn reload_settings(&mut self) -> bool {
    let was_shuffled = self.settings.values()["shuffle"] == true;
    let volume = self.settings.output_volume();
    if self.settings.reload().is_err() {
      return false;
    }
    let shuffled = self.settings.values()["shuffle"] == true;
    if was_shuffled != shuffled {
      self.queue.shuffle(shuffled, self.output.status.is_busy());
    }
    if self.settings.output_volume() != volume {
      let _ = self.output.set_volume(self.settings.output_volume());
    }
    true
  }

  pub fn startup(&mut self, app: &tauri::AppHandle, resume: bool) {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let option = |key| {
      args
        .windows(2)
        .find(|pair| pair[0] == key)
        .map(|a| a[1].clone())
    };
    let saved_device =
      option("--device").or_else(|| self.settings.values()["device"].as_str().map(str::to_owned));
    if let Some(id) = saved_device.filter(|id| id != "0" && id != "local") {
      // Allow passive discovery to repopulate the saved UUID before loading.
      let until = Instant::now() + Duration::from_secs(2);
      while self.output.select(&id).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
      }
      let _ = self.settings.select_device(self.output.device());
    }
    if self.settings.values()["scan_folders"] != false {
      self.library.rescan();
    }
    // update_resume_pending has already checked the target app version.
    let snapshot = if resume {
      crate::sidecar_utils::update_resume_path(app)
        .ok()
        .and_then(|path| {
          let bytes = std::fs::read(&path).ok()?;
          std::fs::remove_file(path).ok()?;
          serde_json::from_slice::<Value>(&bytes).ok()
        })
    } else {
      None
    };
    let result = self.restore(snapshot, &args);
    if let Err(error) = result {
      log::warn!("Playback startup: {error}");
    }
  }

  pub(super) fn restore(&mut self, snapshot: Option<Value>, args: &[String]) -> Result<(), String> {
    let flag = |key| args.iter().any(|a| a == key);
    let queue_only = flag("--queue") || flag("-q");
    let start = flag("--start-playing");
    let mut uris = Vec::new();
    let mut position = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
      match arg.as_str() {
        "--position" => position = iter.next().and_then(|x| x.parse::<f64>().ok()),
        "--device" | "--db-path" | "--settings-path" => {
          iter.next();
        }
        _ if arg.starts_with('-') || arg.starts_with("music-caster:") => {}
        _ => uris.push(arg.clone()),
      }
    }
    if snapshot.is_none() && !uris.is_empty() {
      let target = args
        .windows(2)
        .find(|a| a[0] == "--device")
        .map(|a| a[1].as_str());
      return self.add(uris, queue_only, flag("-n") || flag("--playnext"), target);
    }
    let settings = self.settings.values();
    if snapshot.is_some() || settings["persistent_queue"] == true {
      let saved = snapshot.as_ref().unwrap_or(settings);
      self.queue = serde_json::from_value(saved["queues"].clone()).unwrap_or_default();
      self.queue.retain(|uri| {
        uri.starts_with("https://") || uri.starts_with("http://") || mc_library::is_audio(uri)
      });
      let saved_position = saved["position"].as_f64().unwrap_or_default();
      let position = if snapshot.is_some() {
        saved_position
      } else {
        position.unwrap_or(saved_position)
      }
      .max(0.0);
      if snapshot.is_some() || start {
        if self.queue.ensure_current() {
          self.load(position, snapshot.is_none() && queue_only)?;
        }
      } else if position > 0.0 && self.queue.current().is_some() {
        self.load(position, true)?;
      }
    } else if settings["populate_queue_startup"] == true || start {
      self.queue.add_library(self.library.tracks());
      if start && !queue_only && self.queue.ensure_current() {
        self.load(0.0, false)?;
      }
    }
    Ok(())
  }

  fn save(&mut self) {
    self.checkpoint = Instant::now();
    if self.settings.values()["persistent_queue"] == true {
      if let Err(error) = self
        .settings
        .save_queue(json!(self.queue), self.output.position())
      {
        log::warn!("Could not persist queue: {error}");
      }
    }
  }

  fn status(&self) -> PlayerStatus {
    let settings = self.settings.values();
    let mut state = PlayerStatus::new();
    state.status = self.output.status.clone();
    state.output_device = Some(
      self
        .output
        .device()
        .unwrap_or(crate::api::LOCAL_DEVICE_ID)
        .to_owned(),
    );
    state.volume = self.settings.volume();
    state.lang = settings["lang"]
      .as_str()
      .filter(|lang| !lang.is_empty())
      .unwrap_or("en")
      .into();
    state.shuffle = settings["shuffle"] == true;
    state.repeat = match settings["repeat"].as_bool() {
      Some(true) => RepeatMode::One,
      Some(false) => RepeatMode::All,
      None => RepeatMode::Off,
    };
    state.queue_position = self.queue.position() as i32;
    state.queue_length = self.queue.len() as i32;
    for uri in self.queue.visible() {
      let tags = self.library.tags(uri);
      let track = title(uri, &tags);
      let artist = text(&tags, "artist");
      let album = text(&tags, "album");
      let length = tags["length"].as_f64();
      let number = tags["track_number"].as_str().map(str::to_owned);
      let total = tags["track_total"].as_str().map(str::to_owned);
      let label = if artist.is_empty() {
        track.clone()
      } else {
        settings["track_format"]
          .as_str()
          .unwrap_or("&artist - &title")
          .replace("&artist", &artist)
          .replace("&title", &track)
          .replace("&album", &album)
          .replace("&alb", &album)
          .replace("&trck", number.as_deref().unwrap_or_default())
      };
      if state.queue.len() == self.queue.position() && self.queue.current().is_some() {
        state.file_name = uri.into();
        state.title = track;
        state.artist = artist;
        state.album = album;
        state.track_position = self.output.position();
        state.track_length = self.output.duration();
        if state.track_length == 0.0 {
          state.track_length = length.unwrap_or_default();
        }
      }
      state
        .queue
        .push(QueueTrack(uri.into(), label, length, number, total));
    }
    if self.output.capturing() {
      state.title = mc_sources::SYSTEM_AUDIO.to_owned();
      state.file_name.clear();
      state.album.clear();
      state.artist.clear();
      state.track_position = 0.0;
      state.track_length = 0.0;
    }
    state
  }

  fn load(&mut self, position: f64, paused: bool) -> Result<(), String> {
    let Some(uri) = self.queue.current() else {
      self.output.stop();
      return Ok(());
    };
    let result = self.library.resolve(uri).and_then(|(audio, tags)| {
      self.output.load(
        &audio,
        tags,
        position,
        paused,
        self.settings.output_volume(),
      )
    });
    if result.is_err() {
      self.output.stop();
    }
    result
  }

  fn add(
    &mut self,
    entries: Vec<String>,
    queue: bool,
    next: bool,
    device: Option<&str>,
  ) -> Result<(), String> {
    let uris = mc_sources::expand(&entries, &self.settings.values()["playlists"]);
    if uris.is_empty() {
      return Err("No playable files or URLs".into());
    }
    // A desktop capture request names the receiver the user saw. Ordinary
    // file opens and deep links have no target. Never start sharing if the
    // selected output changed before the command reached the player.
    if uris.iter().any(|uri| uri == mc_sources::SYSTEM_AUDIO) {
      if queue
        || next
        || device.is_none()
        || device != self.output.device()
        || !self.settings.still_enabled()
        || entries.len() != 1
        || !entries[0]
          .replace([' ', '_'], "")
          .eq_ignore_ascii_case("systemaudio")
      {
        return Err("Start System Audio directly on a selected Cast device".into());
      }
      let (uri, tags) = self.library.resolve(mc_sources::SYSTEM_AUDIO)?;
      self.output.stop();
      return self
        .output
        .load(&uri, tags, 0.0, false, self.settings.output_volume());
    }
    if let Some(id) = device {
      self.switch(id)?;
    }
    let settings = self.settings.values();
    self.library.index(
      uris
        .iter()
        .filter(|uri| !uri.starts_with("http") && uri.as_str() != mc_sources::SYSTEM_AUDIO)
        .cloned()
        .collect(),
    );
    self.queue.add(uris, queue, next, settings);
    if !queue && !next {
      if settings["queue_library"] == true {
        self.queue.add_library(self.library.tracks());
      }
      self.load(0.0, false)?;
    }
    self.save();
    Ok(())
  }

  fn change(&mut self, name: &str, value: Value) -> Result<(), String> {
    let changed = self.settings.values()[name] != value;
    self
      .settings
      .change(name, value)
      .map_err(|e| e.to_string())?;
    match name {
      "volume" | "muted" => self.output.set_volume(self.settings.output_volume())?,
      "persistent_queue" => self.save(),
      "shuffle" if changed => {
        self.queue.shuffle(
          self.settings.values()["shuffle"] == true,
          self.output.status.is_busy(),
        );
        self.save();
      }
      _ => {}
    }
    Ok(())
  }

  fn switch(&mut self, id: &str) -> Result<(), String> {
    if self.output.device().unwrap_or("0") == id {
      return Ok(());
    }
    let status = self.output.status.clone();
    let capturing = self.output.capturing();
    let position = self.output.position();
    self.output.select(id)?;
    self
      .settings
      .select_device(self.output.device())
      .map_err(|e| e.to_string())?;
    if status.is_busy() && !capturing {
      self.load(position, status.is_paused())?;
    }
    Ok(())
  }

  fn skip(&mut self, times: usize, previous: bool, ignore_timestamps: bool) -> Result<(), String> {
    if !ignore_timestamps
      && times == 1
      && let Some(uri) = self.queue.current()
    {
      let tags = self.library.tags(uri);
      if tags["length"].as_f64().unwrap_or_default() > 600.0 {
        let mut stamps = tags["timestamps"]
          .as_array()
          .into_iter()
          .flatten()
          .filter_map(Value::as_f64);
        let pos = self.output.position();
        let target = if previous {
          stamps.rfind(|&s| s < pos - 5.0)
        } else {
          stamps.find(|&s| s > pos)
        };
        if let Some(target) = target {
          return self.output.seek(target);
        }
      }
    }
    if self.settings.values()["repeat"] == true {
      self.change("repeat", json!(false))?;
    }
    if previous {
      self.queue.previous(times);
    } else {
      self.queue.advance(times, false, self.settings.values());
    }
    self.load(0.0, false)?;
    self.save();
    Ok(())
  }

  fn action(&mut self, command: Action) -> Response {
    let message = format!("{command:?}");
    match command {
      Action::Play if self.output.status.is_paused() => self.output.pause(false)?,
      Action::Play => {
        if self.queue.is_empty() {
          self.queue.add_library(self.library.tracks());
        }
        if !self.output.status.is_playing() && self.queue.ensure_current() {
          self.load(0.0, false)?;
        }
      }
      Action::Pause if self.output.capturing() => self.output.stop(),
      Action::Pause => self.output.pause(true)?,
      Action::Stop => self.output.stop(),
      Action::Next {
        times,
        ignore_timestamps,
      } => self.skip(times, false, ignore_timestamps)?,
      Action::Prev {
        times,
        ignore_timestamps,
      } => self.skip(times, true, ignore_timestamps)?,
      Action::Seek(position) => {
        if self.output.status.is_busy() {
          self.output.seek(position)?;
        }
      }
      Action::Repeat => {
        let value = match self.settings.values()["repeat"].as_bool() {
          None => json!(false),
          Some(false) => json!(true),
          Some(true) => Value::Null,
        };
        self.change("repeat", value)?;
      }
      Action::Shuffle => {
        self.change("shuffle", json!(self.settings.values()["shuffle"] != true))?
      }
      Action::Activate => return Err("Activation requires the desktop".into()),
    }
    Ok(Reply::Json(json!({"message": message})))
  }

  fn modify(&mut self, action: QueueAction, indices: Vec<usize>) -> Response {
    match action {
      QueueAction::NextUp => self.queue.move_next(
        &indices,
        self.settings.values()["reversed_play_next"] == true,
      ),
      QueueAction::Remove => {
        if self
          .queue
          .remove(&indices, self.settings.values()["repeat"].as_bool())
          && self.output.status.is_busy()
        {
          self.load(0.0, self.output.status.is_paused())?;
        }
      }
      QueueAction::Clear => {
        self.output.stop();
        self.queue.clear();
      }
    }
    self.save();
    Ok(Reply::Empty)
  }

  pub fn handle(&mut self, command: Request) -> Response {
    match command {
      Request::State => Ok(Reply::Json(json!(self.status()))),
      Request::UpdatePlayback => {
        let snapshot = if self.output.status.is_playing() && !self.output.capturing() {
          json!({"position":self.output.position(), "queues":self.queue})
        } else {
          Value::Null
        };
        Ok(Reply::Json(snapshot))
      }
      Request::Action(command) => self.action(command),
      Request::Play {
        uris,
        queue,
        play_next,
        device,
      } => {
        self.add(uris, queue, play_next, device.as_deref())?;
        Ok(Reply::Json(json!(self.status())))
      }
      Request::ChangeSetting { name, value } => {
        let accepted = self.change(&name, value).is_ok();
        Ok(Reply::Text(accepted.to_string()))
      }
      Request::ModifyQueue { action, indices } => self.modify(action, indices),
      Request::Devices { friendly } => Ok(Reply::Json(self.output.devices(friendly))),
      Request::RefreshDevices => {
        self.output.refresh()?;
        Ok(Reply::Text("true".into()))
      }
      Request::ChangeDevice(id) => {
        self.switch(&id)?;
        Ok(Reply::Text("True".into()))
      }
      Request::AlbumArt => Ok(
        self
          .library
          .album_art(self.queue.current().filter(|_| !self.output.capturing())),
      ),
      Request::GetTimer => Ok(Reply::Text(self.timer.get())),
      Request::SetTimer(input) => self
        .timer
        .set(&input, self.settings.values())
        .map(Reply::Text),
      _ => Err("Unsupported player command".into()),
    }
  }

  pub fn tick(&mut self) {
    if let Some(action) = self.timer.expired() {
      self.output.stop();
      let _ = self.inhibitor.set_playing(false);
      if self.settings.still_enabled()
        && let Err(e) = action.execute()
      {
        log::error!("Timer action failed: {e}");
      }
    }
    let capturing = self.output.capturing();
    let finished = self.output.finished();
    if finished && capturing {
      self.output.stop();
    } else if finished {
      self.queue.advance(1, true, self.settings.values());
      if let Err(error) = self.load(0.0, false) {
        log::error!("Cannot advance playback: {error}");
      }
      self.save();
    }
    if self.output.status.is_playing() && self.checkpoint.elapsed() > Duration::from_millis(2500) {
      self.save();
    }
    if let Err(e) = self.inhibitor.set_playing(self.output.status.is_playing()) {
      log::warn!("Cannot change sleep inhibition: {e}");
    }
    self.update_presence();
  }

  fn update_presence(&mut self) {
    if self.settings.values()["discord_rpc"] != true {
      self.presence = None;
      self.last_presence = None;
      return;
    }
    let now = self
      .queue
      .current()
      .filter(|_| self.output.status.is_busy() && !self.output.capturing())
      .and_then(|uri| {
        let tags = self.library.tags(uri);
        let title = text(&tags, "title");
        (!title.is_empty()).then(|| (title, text(&tags, "artist"), self.output.status.is_paused()))
      });
    if self.last_presence != now {
      match &now {
        Some((title, artist, paused)) => {
          if self.presence.is_none() {
            self.presence = mc_presence::Presence::new()
              .map_err(|e| log::warn!("Discord unavailable: {e}"))
              .ok();
          }
          if let Some(presence) = &self.presence {
            presence.update(title, artist, *paused);
          }
        }
        None => {
          if let Some(presence) = &self.presence {
            presence.clear();
          }
        }
      }
      self.last_presence = now;
    }
  }
}

impl Drop for Player {
  fn drop(&mut self) {
    self.library.stop();
    self.save();
    self.output.stop();
  }
}
