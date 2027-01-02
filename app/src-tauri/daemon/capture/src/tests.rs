use super::*;
use futures_util::StreamExt;
use std::pin::pin;

fn simulated() -> Handle {
  let (packets, _) = broadcast::channel(PACKETS);
  let format = Format {
    rate: 48_000,
    channels: 2,
  };
  Handle::new(format, 0.0, packets, CancellationToken::new())
}

#[tokio::test]
async fn header_and_silence_are_frame_aligned_on_each_connection() {
  let handle = simulated();
  let mut stream = pin!(handle.stream());
  let header = stream.next().await.unwrap().unwrap();
  assert_eq!(header.len(), 44);
  assert_eq!(&header[..4], b"RIFF");
  assert_eq!(&header[8..16], b"WAVEfmt ");
  assert_eq!(&header[20..24], &[1, 0, 2, 0]);
  assert_eq!(&header[24..28], &48_000u32.to_le_bytes());
  assert_eq!(&header[28..32], &192_000u32.to_le_bytes());
  assert_eq!(&header[32..36], &[4, 0, 16, 0]);
  assert_eq!(&header[36..40], b"data");
  handle.packets.send(vec![0; 8]).unwrap();
  let mut next = pin!(handle.stream());
  assert_eq!(next.next().await.unwrap().unwrap(), header);
  handle.packets.send(vec![0; 12]).unwrap();
  assert_eq!(stream.next().await.unwrap().unwrap(), vec![0; 8]);
  assert_eq!(next.next().await.unwrap().unwrap(), vec![0; 12]);
}

#[tokio::test]
async fn fractional_delay_in_seconds_uses_small_pcm_blocks() {
  let h = simulated();
  let delayed = Handle::new(h.format, 0.125, h.packets, h.stopped);
  let mut stream = pin!(delayed.stream());
  assert_eq!(stream.next().await.unwrap().unwrap().len(), 44);
  assert_eq!(stream.next().await.unwrap().unwrap(), vec![0; 19_200]);
  assert_eq!(stream.next().await.unwrap().unwrap(), vec![0; 4_800]);
}

#[tokio::test]
async fn idle_output_supplies_silence_and_stop_wakes_waiters() {
  let h = simulated();
  let mut stream = pin!(h.stream());
  stream.next().await.unwrap().unwrap();
  assert_eq!(stream.next().await.unwrap().unwrap(), vec![0; 19_200]);
  let stop = h.stopped.clone();
  tokio::spawn(async move { stop.cancel() });
  assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn slow_receiver_drops_old_packets_and_stop_discards_queued_data() {
  let h = simulated();
  let mut stream = pin!(h.stream());
  stream.next().await.unwrap().unwrap();
  h.packets.send(vec![0; 4]).unwrap();
  for _ in 0..PACKETS {
    h.packets.send(vec![0; 8]).unwrap();
  }
  assert_eq!(stream.next().await.unwrap().unwrap(), vec![0; 8]);
  h.stopped.cancel();
  assert!(stream.next().await.is_none());
  assert!(pin!(h.stream()).next().await.is_none());
}
