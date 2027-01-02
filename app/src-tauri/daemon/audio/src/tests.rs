use super::*;
use std::{
  io::{BufRead, BufReader, Write},
  net::TcpListener,
  sync::mpsc,
  thread,
};
use tempfile::NamedTempFile;

// 8 kHz, mono, signed 16-bit PCM. The device smoke test is opt-in.
fn silence(seconds: u32) -> Vec<u8> {
  let data_len = 16_000 * seconds;
  let mut wav = b"RIFF".to_vec();
  wav.extend((data_len + 36).to_le_bytes());
  wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
  wav.extend(8000u32.to_le_bytes());
  wav.extend(16_000u32.to_le_bytes());
  wav.extend(b"\x02\0\x10\0data");
  wav.extend(data_len.to_le_bytes());
  wav.resize(wav.len() + data_len as usize, 0);
  wav
}

#[test]
fn missing_and_invalid_files_leave_player_idle() {
  let mut audio = Audio::new();
  let mut file = NamedTempFile::new().unwrap();
  file.write_all(b"invalid").unwrap();
  let path = file.path().to_str().unwrap().to_owned();
  assert!(audio.load(&path, 0., false, 100.).is_err());
  drop(file);
  assert!(audio.load(&path, 0., false, 100.).is_err());
  audio.pause();
  audio.play();
  audio.stop();
  assert!(audio.seek(1.).is_err());
  assert_eq!(audio.duration(), 0.);
  assert_eq!(audio.position(), 0.);
  assert!(!audio.finished());
  assert!(audio.output.is_none() && audio.runtime.is_none());
}

#[test]
fn fallback_is_limited_to_unsupported_local_containers() {
  assert_eq!(fallback::demuxer("file.WMA"), Some("asf"));
  assert_eq!(fallback::demuxer("clip.opus"), Some("ogg"));
  assert_eq!(fallback::demuxer("recording.OGG"), Some("ogg"));
  for name in ["playlist.m3u", "file.mp3", "opus", "a.wma.bak"] {
    assert_eq!(fallback::demuxer(name), None);
  }
  // File extensions do not override a working native decoder.
  let mut wav = tempfile::Builder::new().suffix(".opus").tempfile().unwrap();
  wav.write_all(&silence(1)).unwrap();
  let media = Audio::new().open(wav.path().to_str().unwrap(), 0.).unwrap();
  assert!(media.decoder.is_none());
}

#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn decode_silent_wma_and_opus_from_offset() {
  let temp = tempfile::tempdir().unwrap();
  let input = temp.path().join("input.wav");
  std::fs::write(&input, silence(3)).unwrap();
  for (ext, codec) in [("wma", "wmav2"), ("opus", "libopus"), ("ogg", "libopus")] {
    let path = temp.path().join(format!("-silent track & test.{ext}"));
    let status = std::process::Command::new("ffmpeg")
      .args(["-v", "error", "-i"])
      .arg(&input)
      .args(["-ar", "48000", "-c:a", codec])
      .arg(&path)
      .status()
      .unwrap();
    assert!(status.success());
    let mut audio = Audio::new();
    let uri = path.to_str().unwrap();
    let mut media = audio.open(uri, 1.).unwrap();
    assert!(media.decoder.is_some());
    let duration = media.source.total_duration().unwrap().as_secs_f64();
    assert!((duration - 3.).abs() < 0.1);
    let frames = media.source.by_ref().count() / 2;
    assert!(frames.abs_diff(96_000) < 4800, "{ext}: {frames} frames");
    drop(media);
    let media = audio.open(uri, 0.5).unwrap();
    let (player, _output) = Player::new();
    audio
      .start(player, media, Duration::from_millis(500), true, 0.)
      .unwrap();
    assert_eq!(audio.position(), 0.5);
    // Reap the decoder even when no one is draining stdout.
    audio.stop();
    std::fs::remove_file(&path).unwrap();
  }
}

#[test]
fn local_file_plays_pauses_and_reaches_eof() {
  let mut audio = Audio::new();
  let mut file = NamedTempFile::new().unwrap();
  file.write_all(&silence(1)).unwrap();
  let media = audio.open(file.path().to_str().unwrap(), 0.).unwrap();
  let (player, mut output) = Player::new();
  audio
    .start(player, media, Duration::ZERO, true, 120.)
    .unwrap();
  assert_eq!(audio.duration(), 1.);
  assert_eq!(audio.track.as_ref().unwrap().player.volume(), 1.);
  audio.set_volume(35.);
  assert_eq!(audio.track.as_ref().unwrap().player.volume(), 0.35);
  output.by_ref().take(1000).for_each(drop);
  assert_eq!(audio.position(), 0.);
  audio.play();
  output.by_ref().take(3000).for_each(drop);
  assert!(audio.position() > 0.);
  audio.pause();
  output.by_ref().take(1000).for_each(drop);
  let paused = audio.position();
  output.by_ref().take(8000).for_each(drop);
  assert_eq!(audio.position(), paused);
  assert!(!audio.finished());
  audio.play();
  output.take(9000).for_each(drop);
  assert!(audio.finished());
  audio.stop();
  assert!(!audio.finished());
  assert_eq!(audio.duration(), 0.);
}

#[test]
fn restore_and_seek_while_paused() {
  let mut audio = Audio::new();
  let mut file = NamedTempFile::new().unwrap();
  file.write_all(&silence(2)).unwrap();
  let media = audio.open(file.path().to_str().unwrap(), 0.).unwrap();
  let (player, output) = Player::new();
  // Rodio processes seeks on the thread draining the player.
  let worker = thread::spawn(move || output.for_each(drop));
  audio
    .start(player, media, Duration::from_secs(1), true, 40.)
    .unwrap();
  assert_eq!(audio.position(), 1.);
  audio.seek(0.25).unwrap();
  assert_eq!(audio.position(), 0.25);
  assert!(audio.seek(f64::NAN).is_err());
  assert!(audio.seek(-1.).is_err());
  assert_eq!(
    seek_position(10., Some(Duration::from_secs(2)))
      .unwrap()
      .as_secs(),
    2
  );
  audio.stop();
  worker.join().unwrap();
}

#[test]
fn http_starts_decoding_before_the_body_finishes() {
  let server = TcpListener::bind("127.0.0.1:0").unwrap();
  let uri = format!("http://{}/silence.wav", server.local_addr().unwrap());
  let (done, wait) = mpsc::channel();
  let worker = thread::spawn(move || {
    let (mut socket, _) = server.accept().unwrap();
    let request = BufReader::new(&socket);
    for line in request.lines() {
      if line.unwrap().is_empty() {
        break;
      }
    }
    let wav = silence(10);
    write!(
      socket,
      "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n",
      wav.len()
    )
    .unwrap();
    socket.write_all(&wav[..80_000]).unwrap();
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
  });

  let mut audio = Audio::new();
  let mut media = audio.open(&uri, 0.).unwrap();
  assert_eq!(media.source.next(), Some(0.));
  assert_eq!(media.source.total_duration(), Some(Duration::from_secs(10)));
  drop(media);
  done.send(()).unwrap();
  worker.join().unwrap();
}

#[test]
#[ignore = "requires an available default output device"]
fn play_silence_on_default_output() {
  let mut file = NamedTempFile::new().unwrap();
  file.write_all(&silence(1)).unwrap();
  let mut audio = Audio::new();
  audio
    .load(file.path().to_str().unwrap(), 0.25, true, 0.)
    .unwrap();
  assert_eq!(audio.position(), 0.25);
  audio.play();
  thread::sleep(Duration::from_millis(200));
  assert!(audio.position() > 0.25);
  audio.pause();
  audio.seek(0.7).unwrap();
  audio.play();
  for _ in 0..40 {
    if audio.finished() {
      break;
    }
    thread::sleep(Duration::from_millis(50));
  }
  assert!(audio.finished());
  audio.stop();
}
