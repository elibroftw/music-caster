//! Live WAV output from the default playback device.
//!
//! The player owns a Capture for the lifetime of one explicit System Audio
//! cast. Only expose its Handle through the current receiver's media grant.

use futures_util::{Stream, stream};
use std::{io, time::Duration};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "linux")]
#[path = "pulse.rs"]
mod platform;
#[cfg(windows)]
#[path = "wasapi.rs"]
mod platform;

// Keep at most 16 recent packets, even when a receiver falls behind.
#[cfg(any(windows, target_os = "linux", test))]
const PACKETS: usize = 16;
type Sender = broadcast::Sender<Vec<u8>>;

#[derive(Copy, Clone)]
struct Format {
  rate: u32,
  channels: u16,
}

impl Format {
  fn bytes(self, frames: u32) -> usize {
    frames as usize * self.channels as usize * 2
  }

  fn header(self) -> Vec<u8> {
    // A live response can't seek back to patch the final WAV length.
    // Keep the sidecar's long, finite PCM size for receiver compatibility.
    let data_size: u32 = 2_000_000_000;
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend((data_size + 36).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0");
    header.extend(self.channels.to_le_bytes());
    header.extend(self.rate.to_le_bytes());
    header.extend((self.bytes(self.rate) as u32).to_le_bytes());
    header.extend((self.channels * 2).to_le_bytes());
    header.extend(b"\x10\0data");
    header.extend(data_size.to_le_bytes());
    header
  }
}

/// Owning guard. Dropping it closes the native stream and all HTTP bodies,
/// even if a receiver holds onto a Handle or has unread audio buffered.
pub struct Capture {
  #[cfg(any(windows, target_os = "linux"))]
  _input: platform::Input,
  handle: Handle,
}

impl Capture {
  #[cfg(any(windows, target_os = "linux"))]
  pub fn start(delay_seconds: f64) -> Result<Self, String> {
    let (packets, _) = broadcast::channel(PACKETS);
    let stopped = CancellationToken::new();
    let (input, format) = platform::open(packets.clone(), stopped.clone())?;
    Ok(Self {
      _input: input,
      handle: Handle::new(format, delay_seconds, packets, stopped),
    })
  }

  #[cfg(not(any(windows, target_os = "linux")))]
  pub fn start(_: f64) -> Result<Self, String> {
    Err("System audio requires WASAPI or a PulseAudio monitor".into())
  }

  pub fn handle(&self) -> Handle {
    self.handle.clone()
  }
}

impl Drop for Capture {
  fn drop(&mut self) {
    self.handle.stopped.cancel();
  }
}

#[derive(Clone)]
pub struct Handle {
  format: Format,
  delay_frames: u32,
  packets: Sender,
  stopped: CancellationToken,
}

impl Handle {
  #[cfg(any(windows, target_os = "linux", test))]
  fn new(format: Format, seconds: f64, packets: Sender, stopped: CancellationToken) -> Self {
    Self {
      format,
      delay_frames: (seconds.clamp(0.0, 60.0) * f64::from(format.rate)).round() as u32,
      packets,
      stopped,
    }
  }

  /// Every HTTP connection starts at a new PCM header and the live edge.
  /// A slow client skips dropped packets without delaying audio callbacks.
  pub fn stream(&self) -> impl Stream<Item = io::Result<Vec<u8>>> + Send + 'static + use<> {
    let mut header = Some(self.format.header());
    let mut delay = self.delay_frames;
    let format = self.format;
    let stopped = self.stopped.clone();
    stream::unfold(self.packets.subscribe(), move |mut rx| {
      let head = header.take();
      let padding = if head.is_none() {
        delay.min(format.rate / 10)
      } else {
        0
      };
      delay -= padding;
      let stopped = stopped.clone();
      async move {
        if stopped.is_cancelled() {
          return None;
        }
        let bytes = if let Some(header) = head {
          header
        } else if padding > 0 {
          vec![0; format.bytes(padding)]
        } else {
          // WASAPI may not produce callbacks while the device is silent.
          // Keep the receiver alive with 100 ms of PCM for each idle interval.
          loop {
            let wait = tokio::time::timeout(Duration::from_millis(100), rx.recv());
            match stopped.run_until_cancelled(wait).await? {
              Ok(Ok(packet)) => break packet,
              Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
              Ok(Err(broadcast::error::RecvError::Closed)) => return None,
              Err(_) => break vec![0; format.bytes(format.rate / 10)],
            }
          }
        };
        Some((Ok(bytes), rx))
      }
    })
  }
}

#[cfg(test)]
mod tests;
