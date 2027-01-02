use super::Queue;
use serde_json::{Value, from_value, json, to_value};

fn queue(done: &[&str], music: &[&str], next: &[&str]) -> Queue {
  from_value(json!({"done":done,"music":music,"next":next})).unwrap()
}

fn tracks<const N: usize>(uris: [&str; N]) -> Vec<String> {
  uris.map(String::from).to_vec()
}

#[test]
fn update_snapshot_preserves_all_three_queues_and_frontend_order() {
  let snapshot = json!({"position":3.2,"queues":{"done":["a"],"music":["b","d"],"next":["c"]}});
  let q: Queue = from_value(snapshot["queues"].clone()).unwrap();
  assert_eq!(q.current(), Some("b"));
  assert_eq!(q.position(), 1);
  assert_eq!(q.len(), 4);
  assert_eq!(q.visible().collect::<Vec<_>>(), ["a", "b", "c", "d"]);
  assert_eq!(to_value(q).unwrap(), snapshot["queues"]);
  let partial: Queue = from_value(json!({"music":["a"]})).unwrap();
  assert_eq!(partial, queue(&[], &["a"], &[]));
  assert!(from_value::<Queue>(json!({"done":true})).is_err());
}

#[test]
fn add_preserves_explicit_next_up_and_naturally_sorts_filenames() {
  let mut q = queue(&["past"], &["old"], &["next"]);
  q.add(vec![], false, false, &Value::Null);
  assert_eq!(q.current(), Some("old"));
  q.add(
    tracks(["a/ÉCHO 10.mp3", "z/echo 2.ogg", "echo 01.mp3"]),
    false,
    false,
    &Value::Null,
  );
  assert_eq!(
    q.visible().collect::<Vec<_>>(),
    ["echo 01.mp3", "next", "z/echo 2.ogg", "a/ÉCHO 10.mp3"]
  );
  q.add(tracks(["end"]), true, false, &Value::Null);
  q.add(
    tracks(["z", "x"]),
    true,
    true,
    &json!({"reversed_play_next":true}),
  );
  assert_eq!(q.next, tracks(["x", "z", "next"]));
  assert_eq!(q.visible().last(), Some("end"));
}

#[test]
fn library_keeps_history_and_adds_each_new_uri_once() {
  let mut q = queue(&["a"], &["b", "b"], &["next"]);
  q.add_library(tracks(["new", "next", "a", "new", "b"]));
  assert_eq!(q, queue(&["a"], &["b", "b", "new"], &["next"]));
}

#[test]
fn restoring_filters_invalid_files_and_prefers_next_then_history() {
  let mut q = queue(&["past"], &["bad"], &["bad", "next"]);
  q.retain(|uri| uri != "bad");
  assert!(q.ensure_current());
  assert_eq!(q.current(), Some("next"));
  assert!(!q.advance(1, true, &Value::Null));
  assert!(q.ensure_current());
  assert_eq!(q.current(), Some("past"));
  q.clear();
  assert!(!q.ensure_current());
  assert!(q.is_empty());
}

#[test]
fn next_and_previous_preserve_the_explicit_next_up_queue() {
  let mut q = queue(&["a", "b"], &["c", "f"], &["d", "e"]);
  let original = q.clone();
  assert!(q.previous(2));
  assert_eq!(q, queue(&[], &["a", "f"], &["b", "c", "d", "e"]));
  assert!(q.advance(2, false, &Value::Null));
  assert_eq!(q, original);
  assert!(q.advance(2, false, &Value::Null));
  assert_eq!(q.current(), Some("e"));
  assert!(!q.advance(usize::MAX, false, &Value::Null));
  assert_eq!(q.position(), 6);
  assert!(q.previous(usize::MAX));
  assert_eq!(q.current(), Some("a"));
}

#[test]
fn repeat_one_holds_only_at_a_natural_end_and_all_wraps() {
  let mut q = queue(&["a"], &["b"], &["c"]);
  assert!(q.advance(1, true, &json!({"repeat":true})));
  assert_eq!(q.current(), Some("b"));
  assert!(q.advance(1, false, &json!({"repeat":true})));
  assert_eq!(q.current(), Some("c"));
  assert!(q.advance(1, true, &json!({"repeat":false})));
  assert_eq!(q, queue(&[], &["a", "b", "c"], &[]));
  assert!(q.advance(usize::MAX, false, &json!({"repeat":false})));
  assert_eq!(q.position(), usize::MAX % 3);
}

#[test]
fn smart_queue_skips_only_on_completion_and_is_bounded_when_all_exceed_threshold() {
  let mut q = queue(&[], &["a", "c"], &["b"]);
  let settings = json!({"smart_queue":true,"skips":{"a":6,"b":8,"c":5},"repeat":false});
  assert!(q.advance(1, true, &settings));
  assert_eq!(q.current(), Some("c"));
  assert!(q.advance(1, false, &settings));
  assert_eq!(q.current(), Some("a"));
  let all = json!({"smart_queue":true,"skips":{"a":6,"b":8,"c":9},"repeat":false});
  assert!(q.advance(1, true, &all));
  assert_eq!(q.current(), Some("b"));
}

#[test]
fn shuffle_preserves_current_and_next_unshuffle_restores_natural_order() {
  let mut q = queue(&["3"], &["2", "1"], &["next"]);
  q.shuffle(true, true);
  assert_eq!(q.current(), Some("2"));
  assert_eq!(q.position(), 0);
  assert_eq!(q.next, tracks(["next"]));
  q.shuffle(false, true);
  assert_eq!(q, queue(&["1"], &["2", "3"], &["next"]));
  q.clear();
  q.shuffle(true, true);
  assert!(q.is_empty());
}

#[test]
fn moving_rows_uses_original_indices_and_excludes_current_and_next_rows() {
  let mut q = queue(&["a", "b"], &["c", "d", "e", "f"], &["next"]);
  q.move_next(&[5, 1, 0, 1, usize::MAX, 2, 3], false);
  assert_eq!(q, queue(&[], &["c", "d", "f"], &["next", "a", "b", "e"]));
  q.move_next(&[6, 5], true);
  assert_eq!(q, queue(&[], &["c"], &["d", "f", "next", "a", "b", "e"]));
}

#[test]
fn removing_rows_promotes_first_surviving_next_track_only_when_current_removed() {
  let mut q = queue(&["a", "b"], &["c", "a", "d"], &["e", "f"]);
  assert!(!q.remove(&[0, 0, 4, usize::MAX], None));
  assert_eq!(q, queue(&["b"], &["c", "a", "d"], &["e"]));
  assert!(q.remove(&[1, 4], None));
  assert_eq!(q, queue(&["b"], &["e", "a"], &[]));
  assert!(q.remove(&[2, 1], Some(false)));
  assert_eq!(q, queue(&[], &["b"], &[]));
  assert!(q.remove(&[0], Some(false)));
  assert!(q.is_empty());
}

#[test]
fn next_up_can_be_edited_before_playback_starts() {
  let mut q = queue(&[], &[], &["x", "y"]);
  assert!(!q.remove(&[0], None));
  assert_eq!(q.visible().collect::<Vec<_>>(), ["y"]);
  q.move_next(&[0], true);
  assert!(q.ensure_current());
  assert_eq!(q.current(), Some("y"));
}

#[test]
fn bulk_advance_matches_single_steps_including_next_only_and_wraparound() {
  let settings = json!({"repeat":false});
  for original in [
    queue(&[], &[], &["a", "b", "c"]),
    queue(&["a"], &["b", "d"], &["c"]),
    queue(&[], &["a"], &[]),
    Queue::default(),
  ] {
    let mut single = original.clone();
    for n in 0..30 {
      let mut bulk = original.clone();
      bulk.advance(n, false, &settings);
      assert_eq!(single, bulk);
      single.advance(1, false, &settings);
    }
  }
}

#[test]
fn removal_matches_visible_rows_for_every_subset() {
  for original in [
    queue(&["a", "b"], &["c", "f"], &["d", "e"]),
    queue(&["a"], &[], &["d", "e"]),
    queue(&["a"], &["b", "c", "d"], &[]),
  ] {
    for mask in 0..(1 << original.len()) {
      let indices: Vec<usize> = (0..original.len())
        .filter(|i| mask & (1 << i) != 0)
        .collect();
      let expected: Vec<_> = original
        .visible()
        .enumerate()
        .filter_map(|(i, uri)| (!indices.contains(&i)).then_some(uri))
        .collect();
      let mut changed = original.clone();
      changed.remove(&indices, None);
      assert_eq!(changed.visible().collect::<Vec<_>>(), expected);
    }
  }
}
