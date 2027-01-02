//! Optional decoder for local WMA and Ogg Opus. Rodio still owns playback
//! and the output device. Only raw interleaved PCM travels through the pipe.
use super::{Media, seek_position};
use rodio::{ChannelCount, SampleRate, Source};
use std::{
  env,
  io::{BufRead, BufReader, Read},
  path::Path,
  process::{Child, ChildStdout, Command, Stdio},
  time::Duration,
};

pub(super) fn demuxer(uri: &str) -> Option<&'static str> {
  match Path::new(uri)
    .extension()?
    .to_str()?
    .to_ascii_lowercase()
    .as_str()
  {
    "wma" => Some("asf"),
    "opus" | "ogg" => Some("ogg"),
    _ => None,
  }
}

// Skip relative PATH entries so opening a file from an untrusted working
// directory cannot pick up its tools.
fn tool(name: &str, format: &str) -> Result<Command, String> {
  let executable = format!("{name}{}", env::consts::EXE_SUFFIX);
  let path = env::split_paths(&env::var_os("PATH").unwrap_or_default())
    .filter(|dir| dir.is_absolute())
    .map(|dir| dir.join(&executable))
    .find(|path| path.is_file())
    .ok_or_else(|| {
      format!("This file needs FFmpeg. Install ffmpeg and ffprobe on PATH (missing {name}).")
    })?;
  let mut cmd = Command::new(path);
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
  }
  // Do not let a renamed playlist choose its own demuxer or follow URLs.
  cmd
    .args(["-v", "error", "-protocol_whitelist", "file", "-f", format])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
  Ok(cmd)
}

pub(super) struct Session {
  pub uri: String,
  pub offset: Duration,
  child: Child,
}

impl Drop for Session {
  fn drop(&mut self) {
    // A paused decoder may be blocked on a full pipe. Kill before waiting.
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

pub(super) fn open(uri: &str, format: &str, position: f64) -> Result<Media, String> {
  let path = std::path::absolute(uri).map_err(|e| e.to_string())?;
  let probe = tool("ffprobe", format)?
    .args(["-show_entries", "format=duration", "-of", "csv=p=0", "-i"])
    .arg(&path)
    .output()
    .map_err(|e| format!("Cannot run ffprobe: {e}"))?;
  if !probe.status.success() {
    return Err("Cannot read this WMA or Ogg file".into());
  }
  let duration = String::from_utf8_lossy(&probe.stdout)
    .trim()
    .parse::<f64>()
    .ok()
    .and_then(|s| Duration::try_from_secs_f64(s).ok());
  let offset = seek_position(position, duration)?;
  let child = tool("ffmpeg", format)?
    .args(["-nostdin", "-ss", &offset.as_secs_f64().to_string(), "-i"])
    .arg(path)
    .args([
      "-map", "0:a:0", "-ac", "2", "-ar", "48000", "-f", "f32le", "pipe:1",
    ])
    .spawn()
    .map_err(|e| format!("Cannot run ffmpeg: {e}"))?;
  let mut session = Session {
    uri: uri.into(),
    offset,
    child,
  };
  let mut samples = BufReader::new(session.child.stdout.take().expect("piped stdout"));
  // Prime the stream on the worker. A successful spawn alone doesn't imply
  // that the selected track can be decoded.
  if duration != Some(offset) && samples.fill_buf().map_err(|e| e.to_string())?.is_empty() {
    return Err("FFmpeg could not decode this audio track".into());
  }
  Ok(Media {
    source: Box::new(Pcm { samples, duration }),
    cancel: None,
    decoder: Some(session),
  })
}

struct Pcm {
  samples: BufReader<ChildStdout>,
  duration: Option<Duration>,
}

impl Iterator for Pcm {
  type Item = f32;
  fn next(&mut self) -> Option<f32> {
    let mut sample = [0; 4];
    self.samples.read_exact(&mut sample).ok()?;
    Some(f32::from_le_bytes(sample))
  }
}

impl Source for Pcm {
  fn current_span_len(&self) -> Option<usize> {
    None
  }
  fn channels(&self) -> ChannelCount {
    ChannelCount::new(2).unwrap()
  }
  fn sample_rate(&self) -> SampleRate {
    SampleRate::new(48000).unwrap()
  }
  fn total_duration(&self) -> Option<Duration> {
    self.duration
  }
}
