use std::net::SocketAddrV4;
use std::time::{Duration, Instant};

use oxicast::{
  CastApp, CastClient, CastEvent, Error, IdleReason, Image, MediaInfo, MediaMetadata, MediaStatus,
  PlayerState,
};
use tokio::sync::{mpsc, watch};

use super::{Metadata, Status};

pub(super) fn seconds(position: f64) -> Result<f64, String> {
  if !position.is_finite() || position < 0.0 {
    return Err("Invalid Cast position".into());
  }
  Ok(position)
}

pub(super) fn level(volume: f64) -> Result<f32, String> {
  if !(0.0..=100.0).contains(&volume) {
    return Err("Invalid Cast volume".into());
  }
  Ok((volume / 100.0) as f32)
}

pub(super) enum Command {
  Play,
  Pause,
  Volume(f32),
  Seek(f64),
}

#[derive(Default)]
struct Snapshot {
  status: Status,
  playing_since: Option<Instant>,
}

impl Snapshot {
  fn read(&self) -> Status {
    let mut status = self.status.clone();
    if let Some(start) = self.playing_since {
      status.position += start.elapsed().as_secs_f64();
      if let Some(end) = status.duration {
        status.position = status.position.min(end);
      }
    }
    status
  }

  fn update(&mut self, media: &MediaStatus) {
    self.playing_since = (media.player_state == PlayerState::Playing).then(Instant::now);
    self.status.duration = media.duration.or(self.status.duration);
    self.status.position = media.current_time;
    self.status.loading = media.player_state == PlayerState::Buffering;
    if !self.status.loading {
      self.status.paused = media.player_state == PlayerState::Paused;
    }
    if media.player_state == PlayerState::Idle {
      if media.idle_reason == Some(IdleReason::Finished) {
        self.status.finished = true;
      } else {
        self.status.error = Some(format!("Cast playback ended: {:?}", media.idle_reason));
      }
    }
  }
}

// A fresh pair of channels per load isolates commands and late status updates
// from the previous track. Dropping Session interrupts any pending operation.
pub(super) struct Session {
  commands: mpsc::Sender<Command>,
  snapshot: watch::Receiver<Snapshot>,
}

pub(super) struct Request {
  address: SocketAddrV4,
  media: MediaInfo,
  volume: f32,
  position: f64,
  paused: bool,
  commands: mpsc::Receiver<Command>,
  snapshot: watch::Sender<Snapshot>,
}

impl Session {
  pub fn prepare(
    address: SocketAddrV4,
    url: &str,
    mime: &str,
    position: f64,
    paused: bool,
    volume: f64,
    metadata: Metadata,
  ) -> Result<(Self, Request), String> {
    let position = seconds(position)?;
    let level = level(volume)?;
    let valid_url = |s: &str| s.starts_with("https://") || s.starts_with("http://");
    if !valid_url(url)
      || metadata
        .artwork_url
        .as_deref()
        .is_some_and(|s| !valid_url(s))
    {
      return Err("Cast media requires an HTTP(S) URL".into());
    }
    let stream_type = if metadata.live {
      oxicast::StreamType::Live
    } else {
      oxicast::StreamType::Buffered
    };
    let media =
      MediaInfo::new(url, mime)
        .stream_type(stream_type)
        .metadata(MediaMetadata::MusicTrack {
          title: Some(metadata.title),
          artist: Some(metadata.artist),
          album_name: Some(metadata.album),
          composer: None,
          track_number: None,
          disc_number: None,
          images: metadata
            .artwork_url
            .into_iter()
            .map(|url| Image {
              url,
              width: None,
              height: None,
            })
            .collect(),
        });
    let (tx, commands) = mpsc::channel(32);
    let (snapshot, rx) = watch::channel(Snapshot {
      status: Status {
        position,
        paused,
        volume: Some(volume),
        loading: true,
        ..Status::default()
      },
      playing_since: None,
    });
    Ok((
      Self {
        commands: tx,
        snapshot: rx,
      },
      Request {
        address,
        media,
        volume: level,
        position,
        paused,
        commands,
        snapshot,
      },
    ))
  }

  pub fn send(&self, command: Command) -> Result<(), String> {
    self.commands.try_send(command).map_err(|e| e.to_string())
  }

  pub fn status(&self) -> Status {
    self.snapshot.borrow().read()
  }
}

impl Request {
  pub async fn run(mut self) {
    let snapshot = self.snapshot.clone();
    let mut client = None;
    let mut session_id = None;
    let result = tokio::select! {
      biased;
      _ = snapshot.closed() => Ok(()),
      result = self.play(&mut client, &mut session_id) => result,
    };

    if let Err(error) = result {
      snapshot.send_modify(|s| {
        s.status = s.read();
        s.status.loading = false;
        s.status.error = Some(error.to_string());
        s.playing_since = None;
      });
    }
    if let Some(client) = client {
      // Never stop playback that another sender has taken over.
      let current = client.watch_media_status();
      let ours = current.borrow().as_ref().is_some_and(|media| {
        media.player_state != PlayerState::Idle
          && (session_id == Some(media.media_session_id)
            || (session_id.is_none()
              && media
                .media
                .as_ref()
                .is_some_and(|m| m.content_id == self.media.content_id)))
      });
      if ours {
        let _ = client.disconnect().await;
      } else {
        let _ = client.close().await;
      }
    }
  }

  async fn play(
    &mut self,
    client: &mut Option<CastClient>,
    session_id: &mut Option<i32>,
  ) -> oxicast::Result<()> {
    let connection = CastClient::builder(self.address.ip().to_string(), self.address.port())
      .connect_timeout(Duration::from_secs(5))
      .auto_reconnect(false)
      .connect()
      .await?;
    let client = client.insert(connection);
    let receiver = client.launch_app(&CastApp::DefaultMediaReceiver).await?;
    client.set_volume(self.volume).await?;
    let initial = client
      .load_media(&self.media, !self.paused, self.position, None)
      .await?;
    *session_id = Some(initial.media_session_id);

    // Read the latest status rather than replaying app launch and LOAD events.
    let mut media = client.watch_media_status();
    let mut device = client.watch_receiver_status();
    let mut sync = tokio::time::interval(Duration::from_secs(3));
    sync.tick().await;
    loop {
      if let Some(receiver_status) = device.borrow_and_update().as_ref() {
        if !receiver_status
          .applications
          .iter()
          .any(|a| a.session_id == receiver.session_id)
        {
          return Err(Error::NoApplication);
        }
        let volume = &receiver_status.volume;
        let percent = if volume.muted {
          0.0
        } else {
          (f64::from(volume.level) * 1000.0).round() / 10.0
        };
        self
          .snapshot
          .send_modify(|s| s.status.volume = Some(percent));
      }
      if media.has_changed().unwrap_or(false)
        && let Some(status) = media.borrow_and_update().as_ref()
      {
        if status.media_session_id != initial.media_session_id {
          return Err(Error::NoMediaSession);
        }
        self.snapshot.send_modify(|s| s.update(status));
        if status.player_state == PlayerState::Idle {
          return Ok(());
        }
      }
      tokio::select! {
        command = self.commands.recv() => match command {
          Some(Command::Play) => { client.play().await?; }
          Some(Command::Pause) => { client.pause().await?; }
          Some(Command::Seek(time)) => { client.seek(time).await?; }
          Some(Command::Volume(level)) => { client.set_volume(level).await?; }
          None => return Ok(()),
        },
        event = client.next_event() => match event {
          None | Some(CastEvent::Disconnected(_) | CastEvent::HeartbeatTimeout) => return Err(Error::Disconnected),
          Some(CastEvent::LoadFailed { .. }) => return Err(Error::Internal("Receiver rejected the media".into())),
          _ => {}
        },
        _ = sync.tick() => {
          client.media_status().await?.ok_or(Error::NoMediaSession)?;
        }
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use oxicast::Volume;

  fn status(player_state: PlayerState, idle_reason: Option<IdleReason>) -> MediaStatus {
    MediaStatus {
      media_session_id: 1,
      player_state,
      idle_reason,
      current_time: 12.5,
      duration: None,
      media: None,
      volume: Volume {
        level: 0.2,
        muted: false,
      },
    }
  }

  #[test]
  fn only_a_finished_media_session_advances_the_queue() {
    for reason in [
      IdleReason::Error,
      IdleReason::Cancelled,
      IdleReason::Interrupted,
      IdleReason::Finished,
    ] {
      let mut snapshot = Snapshot::default();
      snapshot.update(&status(PlayerState::Idle, Some(reason)));
      assert_eq!(snapshot.read().finished, reason == IdleReason::Finished);
      assert_eq!(
        snapshot.read().error.is_some(),
        reason != IdleReason::Finished
      );
    }
  }

  #[test]
  fn position_advances_only_during_playback_and_preserves_duration_across_sparse_updates() {
    let mut snapshot = Snapshot::default();
    let mut media = status(PlayerState::Playing, None);
    media.duration = Some(15.0);
    snapshot.update(&media);
    snapshot.playing_since = Some(Instant::now() - Duration::from_secs(5));
    assert_eq!(snapshot.read().position, 15.0);
    snapshot.update(&status(PlayerState::Paused, None));
    let paused = snapshot.read();
    assert_eq!(paused.position, 12.5);
    assert!(paused.paused);
    assert_eq!(paused.duration, Some(15.0));
    snapshot.update(&status(PlayerState::Buffering, None));
    assert!(snapshot.read().loading);
    assert_eq!(snapshot.read().position, 12.5);
  }

  #[test]
  fn rejects_invalid_control_values() {
    assert!(seconds(-1.0).is_err());
    assert!(seconds(f64::INFINITY).is_err());
    assert!(level(f64::NAN).is_err());
    assert!(level(101.0).is_err());
    assert_eq!(level(25.0).unwrap(), 0.25);
  }

  #[tokio::test]
  async fn disconnect_during_handshake_is_reported_without_advancing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(address) = listener.local_addr().unwrap() else {
      unreachable!()
    };
    let (session, request) = Session::prepare(
      address,
      "http://127.0.0.1/audio",
      "audio/mpeg",
      0.0,
      false,
      10.0,
      Metadata::default(),
    )
    .unwrap();
    let receiver = async {
      let (stream, _) = listener.accept().await.unwrap();
      assert!(session.status().loading);
      drop(stream);
    };
    tokio::time::timeout(Duration::from_secs(3), async {
      tokio::join!(receiver, request.run());
    })
    .await
    .unwrap();
    let state = session.status();
    assert!(state.error.is_some());
    assert!(!state.loading && !state.finished);
  }
  #[tokio::test]
  async fn replaced_track_cancels_before_connecting() {
    let (session, mut request) = Session::prepare(
      "192.0.2.1:8009".parse().unwrap(),
      "http://192.0.2.2/media",
      "audio/flac",
      5.0,
      true,
      45.0,
      Metadata {
        title: "Example".into(),
        artwork_url: Some("http://192.0.2.2/cover".into()),
        ..Metadata::default()
      },
    )
    .unwrap();
    let state = session.status();
    assert!(state.loading && state.paused);
    assert_eq!(state.volume, Some(45.0));
    assert_eq!(state.position, 5.0);
    let Some(MediaMetadata::MusicTrack { title, images, .. }) = request.media.metadata.as_ref()
    else {
      panic!("not music metadata")
    };
    assert_eq!(title.as_deref(), Some("Example"));
    assert_eq!(images[0].url, "http://192.0.2.2/cover");
    session.send(Command::Seek(42.0)).unwrap();
    assert!(matches!(
      request.commands.try_recv(),
      Ok(Command::Seek(42.0))
    ));
    drop(session);
    assert!(request.snapshot.is_closed());
    tokio::time::timeout(Duration::from_millis(100), request.run())
      .await
      .unwrap();
  }
}
