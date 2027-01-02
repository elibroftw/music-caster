use super::{CancellationToken, Format, Sender};
use std::{
  io::Read,
  process::{Child, Command, Stdio},
  thread,
};

pub(super) struct Input {
  process: Child,
  reader: Option<thread::JoinHandle<()>>,
}

impl Drop for Input {
  fn drop(&mut self) {
    // Closing the writer unblocks read_exact even on a silent device.
    let _ = self.process.kill();
    let _ = self.process.wait();
    if let Some(reader) = self.reader.take() {
      let _ = reader.join();
    }
  }
}

fn pactl(args: &[&str]) -> Result<String, String> {
  let result = Command::new("pactl")
    .args(args)
    .output()
    .map_err(|e| e.to_string())?;
  if !result.status.success() {
    return Err("Could not query the PulseAudio server".into());
  }
  String::from_utf8(result.stdout).map_err(|e| e.to_string())
}

fn monitor(sink: &str, sources: &str) -> Result<String, String> {
  let name = format!("{}.monitor", sink.trim());
  if sink.trim().is_empty()
    || !sources
      .lines()
      .any(|line| line.split_whitespace().nth(1) == Some(&name))
  {
    return Err("No monitor for the default PulseAudio output".into());
  }
  Ok(name)
}

pub(super) fn open(packets: Sender, stopped: CancellationToken) -> Result<(Input, Format), String> {
  let name = monitor(
    &pactl(&["get-default-sink"])?,
    &pactl(&["list", "short", "sources"])?,
  )?;
  // pulseaudio-utils is already packaged by Music Caster and also works on
  // PipeWire with pipewire-pulse. Specify a monitor explicitly, never "default".
  let process = Command::new("parec")
    .args([
      "--raw",
      "--format=s16le",
      "--channels=2",
      "--rate=48000",
      "--latency-msec=20",
      "--property=node.dont-reconnect=true",
      &format!("--device={name}"),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .spawn()
    .map_err(|e| e.to_string())?;
  let mut input = Input {
    process,
    reader: None,
  };
  let mut pcm = input
    .process
    .stdout
    .take()
    .ok_or("No PulseAudio output pipe")?;
  let reader = thread::Builder::new()
    .name("PulseAudio monitor".into())
    .spawn(move || {
      let mut bytes = [0; 960 * 4]; // 20 ms of stereo signed 16-bit PCM
      while !stopped.is_cancelled() && pcm.read_exact(&mut bytes).is_ok() {
        if packets.receiver_count() != 0 {
          let _ = packets.send(bytes.to_vec());
        }
      }
      stopped.cancel();
    })
    .map_err(|e| e.to_string())?;
  input.reader = Some(reader);
  Ok((
    input,
    Format {
      rate: 48000,
      channels: 2,
    },
  ))
}

#[cfg(test)]
#[test]
fn selects_only_the_default_sink_monitor() {
  let sources = "1\tmic\n2\tother.monitor\n3\toutput.monitor\n";
  assert_eq!(monitor("output\n", sources).unwrap(), "output.monitor");
  assert!(monitor("mic", sources).is_err());
  assert!(monitor("", sources).is_err());
}
