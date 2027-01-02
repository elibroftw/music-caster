//! Single-track playback for the experimental daemon. Own this on the daemon's
//! blocking worker thread. The device and HTTP runtime are opened lazily.

mod fallback;

use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use std::{fs::File, num::NonZeroUsize, time::Duration};
use stream_download::{
  Settings, StreamDownload,
  http::HttpStream,
  storage::{bounded::BoundedStorageProvider, memory::MemoryStorageProvider},
};
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::DropGuard;

#[derive(Default)]
pub struct Audio {
  track: Option<Track>,
  output: Option<MixerDeviceSink>,
  runtime: Option<Runtime>,
}

struct Track {
  player: Player,
  duration: Option<Duration>,
  // Stop a network read before dropping the audio device, whose callback
  // could be waiting for more data.
  _cancel: Option<DropGuard>,
  decoder: Option<fallback::Session>,
}

struct Media {
  source: Box<dyn Source + Send>,
  cancel: Option<DropGuard>,
  decoder: Option<fallback::Session>,
}

impl Audio {
  pub fn new() -> Self {
    Self::default()
  }

  /// Replace the current track. Position is in seconds and volume is 0–100.
  /// On failure the player is idle, so the queue can skip the failed track.
  pub fn load(
    &mut self,
    uri: &str,
    position: f64,
    paused: bool,
    volume: f64,
  ) -> Result<(), String> {
    self.track = None;
    let media = self.open(uri, position)?;
    let position = seek_position(position, media.source.total_duration())?;
    if self.output.is_none() {
      let mut output = DeviceSinkBuilder::open_default_sink()
        .map_err(|e| format!("Cannot open an audio output device: {e}"))?;
      output.log_on_drop(false);
      self.output = Some(output);
    }
    let output = self.output.as_ref().expect("device opened above");
    self.start(
      Player::connect_new(output.mixer()),
      media,
      position,
      paused,
      volume,
    )
  }

  fn open(&mut self, uri: &str, position: f64) -> Result<Media, String> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
      if self.runtime.is_none() {
        self.runtime = Some(
          Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?,
        );
      }
      let runtime = self.runtime.as_ref().expect("runtime created above");
      let reader = runtime.block_on(stream(uri))?;
      let cancel = reader.cancellation_token().drop_guard();
      let length = reader.content_length();
      let mut decoder = Decoder::builder().with_data(reader);
      if let Some(bytes) = length {
        decoder = decoder.with_byte_len(bytes);
      }
      let source = decoder
        .build()
        .map_err(|e| format!("Cannot decode stream: {e}"))?;
      Ok(Media {
        source: Box::new(source),
        cancel: Some(cancel),
        decoder: None,
      })
    } else {
      let file = File::open(uri).map_err(|e| format!("Cannot open audio file: {e}"))?;
      if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("Expected a regular audio file".into());
      }
      match Decoder::try_from(file) {
        Ok(source) => Ok(Media {
          source: Box::new(source),
          cancel: None,
          decoder: None,
        }),
        Err(error) => match fallback::demuxer(uri) {
          Some(format) => fallback::open(uri, format, position),
          None => Err(format!("Cannot decode audio file: {error}")),
        },
      }
    }
  }

  fn start(
    &mut self,
    player: Player,
    media: Media,
    position: Duration,
    paused: bool,
    volume: f64,
  ) -> Result<(), String> {
    let duration = media.source.total_duration();
    // Seek while paused to avoid briefly playing the start of the track
    // during an update restore or device handoff.
    player.pause();
    player.set_volume(gain(volume));
    player.append(media.source);
    if media.decoder.is_none() && !position.is_zero() {
      player.try_seek(position).map_err(|e| e.to_string())?;
    }
    if !paused {
      player.play();
    }
    self.track = Some(Track {
      player,
      duration,
      _cancel: media.cancel,
      decoder: media.decoder,
    });
    Ok(())
  }

  pub fn play(&mut self) {
    if let Some(track) = &self.track {
      track.player.play();
    }
  }

  pub fn pause(&mut self) {
    if let Some(track) = &self.track {
      track.player.pause();
    }
  }

  pub fn seek(&mut self, seconds: f64) -> Result<(), String> {
    let track = self.track.as_ref().ok_or("No track loaded")?;
    let position = seek_position(seconds, track.duration)?;
    // Seek the subprocess on the player worker, never in an audio callback.
    if let Some(decoder) = &track.decoder {
      let uri = decoder.uri.clone();
      let paused = track.player.is_paused();
      let volume = f64::from(track.player.volume()) * 100.;
      return self.load(&uri, position.as_secs_f64(), paused, volume);
    }
    track.player.try_seek(position).map_err(|e| e.to_string())
  }

  pub fn set_volume(&mut self, volume: f64) {
    if let Some(track) = &self.track {
      track.player.set_volume(gain(volume));
    }
  }

  pub fn stop(&mut self) {
    self.track = None;
    self.output = None;
  }

  pub fn position(&self) -> f64 {
    self.track.as_ref().map_or(0.0, |track| {
      let offset = track.decoder.as_ref().map_or(Duration::ZERO, |d| d.offset);
      (offset + track.player.get_pos())
        .min(track.duration.unwrap_or(Duration::MAX))
        .as_secs_f64()
    })
  }

  /// Seconds, or zero when the source has no known duration.
  pub fn duration(&self) -> f64 {
    self
      .track
      .as_ref()
      .and_then(|track| track.duration)
      .unwrap_or_default()
      .as_secs_f64()
  }

  /// Only natural end-of-stream advances the queue. Explicit stop clears the track.
  pub fn finished(&self) -> bool {
    self
      .track
      .as_ref()
      .is_some_and(|track| track.player.empty())
  }
}

fn gain(volume: f64) -> f32 {
  if volume.is_finite() {
    (volume.clamp(0.0, 100.0) / 100.0) as f32
  } else {
    0.0
  }
}

fn seek_position(seconds: f64, duration: Option<Duration>) -> Result<Duration, String> {
  let position = Duration::try_from_secs_f64(seconds).map_err(|_| "Invalid playback position")?;
  Ok(position.min(duration.unwrap_or(Duration::MAX)))
}

// Use a circular buffer even for finite URLs so large files and radio streams
// have the same fixed memory budget. Seeking depends on the buffered range.
async fn stream(
  uri: &str,
) -> Result<StreamDownload<BoundedStorageProvider<MemoryStorageProvider>>, String> {
  let url = uri.parse().map_err(|_| "Invalid audio URL")?;
  // Keep any application-installed provider. Enabling reqwest default TLS here
  // would pull a second provider into the Tauri build, which already uses ring.
  #[allow(deprecated, reason = "use the same provider as the desktop app")]
  let _ = rustls::crypto::ring::default_provider().install_default();
  let client = reqwest::Client::builder()
    .connect_timeout(Duration::from_secs(5))
    .read_timeout(Duration::from_secs(10))
    .build()
    .map_err(|e| e.to_string())?;
  let http = HttpStream::new(client, url)
    .await
    .map_err(|_| "Cannot open HTTP audio stream")?;
  let storage = BoundedStorageProvider::new(
    MemoryStorageProvider,
    NonZeroUsize::new(4 * 1024 * 1024).unwrap(),
  );
  let settings = Settings::default()
    .prefetch_bytes(32 * 1024)
    .retry_timeout(Duration::from_secs(15));
  StreamDownload::from_stream(http, storage, settings)
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
