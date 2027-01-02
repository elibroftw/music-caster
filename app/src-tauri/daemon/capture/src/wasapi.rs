use super::{CancellationToken, Format, Sender};
use cpal::{
  ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig,
  traits::{DeviceTrait, HostTrait, StreamTrait},
};

pub(super) type Input = cpal::Stream;

pub(super) fn open(packets: Sender, stopped: CancellationToken) -> Result<(Input, Format), String> {
  // CPAL enables WASAPI loopback when building an input stream on a render
  // endpoint. Never substitute the machine's default recording device.
  let host = cpal::host_from_id(cpal::HostId::Wasapi).map_err(|e| e.to_string())?;
  let output = host
    .default_output_device()
    .ok_or("No default audio output")?;
  let config = output.default_output_config().map_err(|e| e.to_string())?;
  let format = Format {
    rate: config.sample_rate(),
    channels: config.channels().min(2),
  };
  let input = match config.sample_format() {
    SampleFormat::F32 => build::<f32>,
    SampleFormat::I16 => build::<i16>,
    SampleFormat::I32 => build::<i32>,
    other => return Err(format!("Unsupported WASAPI format: {other}")),
  }(&output, config.into(), packets, stopped)
  .map_err(|e| e.to_string())?;
  input.play().map_err(|e| e.to_string())?;
  Ok((input, format))
}

fn build<T: SizedSample>(
  device: &cpal::Device,
  config: StreamConfig,
  packets: Sender,
  stopped: CancellationToken,
) -> Result<Input, cpal::Error>
where
  i16: FromSample<T>,
{
  let channels = usize::from(config.channels);
  device.build_input_stream(
    config,
    move |samples: &[T], _| {
      if packets.receiver_count() == 0 {
        return;
      }
      // Keep front left/right for surround outputs. Limit packet size even
      // when the host delivers a long buffer in one callback.
      for chunk in samples.chunks(1024 * channels) {
        let pcm = chunk
          .chunks_exact(channels)
          .flat_map(|frame| frame.iter().take(2))
          .flat_map(|&sample| sample.to_sample::<i16>().to_le_bytes())
          .collect();
        let _ = packets.send(pcm);
      }
    },
    move |error| {
      if !matches!(error.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
        stopped.cancel();
      }
    },
    None,
  )
}
