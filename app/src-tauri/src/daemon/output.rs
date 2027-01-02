use crate::api::{LOCAL_DEVICE_ID, PlaybackStatus};
use mc_audio::Audio;
use mc_cast::{Cast, Metadata};
use mc_server::Config;
use serde_json::{Value, json};

/// One active transport. The Cast discovery worker survives switches to local
/// audio so a second device selection doesn't have to wait for another scan.
pub(super) struct Output {
  local: Audio,
  cast: Option<Cast>,
  selected: Option<String>,
  config: Config,
  capture: Option<mc_capture::Capture>,
  stream: std::sync::Arc<std::sync::RwLock<Option<mc_capture::Handle>>>,
  delay: f64,
  pub status: PlaybackStatus,
}

impl Output {
  pub fn new(config: Config, library: &super::Library, delay: f64) -> Self {
    #[cfg(not(test))]
    let cast = Cast::new()
      .map_err(|e| log::warn!("Cast discovery unavailable: {e}"))
      .ok();
    #[cfg(test)]
    let cast = None;
    Self {
      local: Audio::new(),
      cast,
      selected: None,
      config,
      capture: None,
      stream: library.capture.clone(),
      delay,
      status: PlaybackStatus::NotPlaying,
    }
  }

  pub fn devices(&self, friendly: bool) -> Value {
    let mut devices = self.cast.as_ref().map(Cast::devices).unwrap_or_default();
    if friendly {
      let mut list: Vec<_> = devices
        .into_iter()
        .map(|(id, name)| format!("{name}::{id}"))
        .collect();
      list.sort_by_key(|s| s.to_lowercase());
      list.insert(0, "Local device::0".into());
      json!(list)
    } else {
      devices.insert(LOCAL_DEVICE_ID.into(), "Local device".into());
      json!(devices)
    }
  }

  pub fn refresh(&mut self) -> Result<(), String> {
    match &self.cast {
      Some(cast) => cast.refresh(),
      None => {
        self.cast = Some(Cast::new()?);
        Ok(())
      }
    }
  }

  pub fn device(&self) -> Option<&str> {
    self.selected.as_deref()
  }

  pub fn capturing(&self) -> bool {
    self.capture.is_some()
  }

  pub fn select(&mut self, id: &str) -> Result<(), String> {
    let local = matches!(id, LOCAL_DEVICE_ID | "local");
    if let Some(cast) = &self.cast {
      cast.select(if local { LOCAL_DEVICE_ID } else { id })?;
    } else if !local {
      return Err("Cast discovery unavailable".into());
    }
    self.local.stop();
    self.end_capture();
    self.config.revoke_media();
    self.selected = (!local).then(|| id.to_owned());
    self.status = PlaybackStatus::NotPlaying;
    Ok(())
  }

  fn receiver(&self) -> Option<&Cast> {
    self.selected.as_ref().and(self.cast.as_ref())
  }

  pub fn load(
    &mut self,
    uri: &str,
    mut tags: Metadata,
    position: f64,
    paused: bool,
    volume: f64,
  ) -> Result<(), String> {
    self.status = PlaybackStatus::NotPlaying;
    self.end_capture();
    if uri == mc_sources::SYSTEM_AUDIO {
      let cast = self
        .receiver()
        .ok_or("Select a Cast device before streaming system audio")?;
      self.config.revoke_media();
      let url = self.config.cast_url(uri, false)?;
      // The receiver may open this URL while load is still in flight.
      // Clear both the grant and stream on every failed startup.
      let result = (|| {
        let capture = mc_capture::Capture::start(self.delay)?;
        *self.stream.write().unwrap() = Some(capture.handle());
        cast.load_with_metadata(&url, "audio/wav", 0.0, paused, volume, tags)?;
        Ok::<_, String>(capture)
      })();
      if result.is_err() {
        self.config.revoke_media();
        self.end_capture();
      }
      self.capture = Some(result?);
      self.status = PlaybackStatus::Playing;
      return Ok(());
    }
    if let Some(cast) = self.receiver() {
      cast.stop()?;
      self.config.revoke_media();
      let remote = uri.starts_with("http://") || uri.starts_with("https://");
      let url = if remote {
        uri.to_owned()
      } else {
        tags.artwork_url = Some(self.config.cast_url(uri, true)?);
        self.config.cast_url(uri, false)?
      };
      let mime = mime_guess::from_path(uri.split(['?', '#']).next().unwrap_or(uri))
        .first_raw()
        .unwrap_or("audio/mpeg");
      cast.load_with_metadata(&url, mime, position, paused, volume, tags)?;
    } else {
      self.local.load(uri, position, paused, volume)?;
    }
    self.status = if paused {
      PlaybackStatus::Paused
    } else {
      PlaybackStatus::Playing
    };
    Ok(())
  }

  pub fn position(&self) -> f64 {
    self
      .receiver()
      .map_or_else(|| self.local.position(), |c| c.status().position)
  }

  pub fn duration(&self) -> f64 {
    self.receiver().map_or_else(
      || self.local.duration(),
      |c| c.status().duration.unwrap_or_default(),
    )
  }

  pub fn set_volume(&mut self, volume: f64) -> Result<(), String> {
    if self.status.is_busy() {
      if let Some(cast) = self.receiver() {
        cast.set_volume(volume)?;
      } else {
        self.local.set_volume(volume);
      }
    }
    Ok(())
  }

  pub fn seek(&mut self, position: f64) -> Result<(), String> {
    if let Some(cast) = self.receiver() {
      cast.seek(position)
    } else {
      self.local.seek(position)
    }
  }

  pub fn pause(&mut self, paused: bool) -> Result<(), String> {
    if self.status.is_busy() {
      if let Some(cast) = self.receiver() {
        if paused {
          cast.pause()?;
        } else {
          cast.play()?;
        }
      } else if paused {
        self.local.pause();
      } else {
        self.local.play();
      }
      self.status = if paused {
        PlaybackStatus::Paused
      } else {
        PlaybackStatus::Playing
      };
    }
    Ok(())
  }

  fn end_capture(&mut self) {
    *self.stream.write().unwrap() = None;
    self.capture = None;
  }

  pub fn stop(&mut self) {
    self.end_capture();
    if let Some(cast) = self.receiver() {
      let _ = cast.stop();
      self.config.revoke_media();
    }
    self.local.stop();
    self.status = PlaybackStatus::NotPlaying;
  }

  /// Errors are not natural ends. In particular a disconnected receiver
  /// must not rapidly consume every item in the queue.
  pub fn finished(&mut self) -> bool {
    if !self.status.is_busy() {
      return false;
    }
    if let Some(cast) = self.receiver() {
      let snapshot = cast.status();
      if let Some(error) = snapshot.error {
        log::warn!("Cast session ended: {error}");
        self.stop();
        return false;
      }
      if !snapshot.loading {
        self.status = if snapshot.paused {
          PlaybackStatus::Paused
        } else {
          PlaybackStatus::Playing
        };
      }
      snapshot.finished
    } else {
      self.local.finished()
    }
  }
}
