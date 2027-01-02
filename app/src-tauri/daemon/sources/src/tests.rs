use super::*;

fn audio(root: &Path, name: &str) -> String {
  let file = root.join(name);
  fs::write(&file, []).unwrap();
  location(&dunce::canonicalize(file).unwrap())
}

#[test]
fn folder_scan_skips_playlists_and_sorts_children() {
  let dir = tempfile::tempdir().unwrap();
  let root = dir.path();
  let nested = root.join("disc2");
  fs::create_dir(&nested).unwrap();
  let third = audio(&nested, "c.m4a");
  let second = audio(root, "b.FLAC");
  let first = audio(root, "a.mp3");
  fs::write(root.join("album.m3u"), "a.mp3").unwrap();
  fs::write(root.join("cover.png"), []).unwrap();
  assert_eq!(
    expand(&[location(root)], &Value::Null),
    [first, second, third]
  );
}

#[test]
fn nested_playlists_resolve_relative_entries_and_break_cycles() {
  let dir = tempfile::tempdir().unwrap();
  let root = dir.path();
  let nested = root.join("lists");
  fs::create_dir(&nested).unwrap();
  let track = audio(root, "first song.wav");
  let file_uri = Url::from_file_path(root.join("first song.wav")).unwrap();
  fs::write(
    root.join("outer.m3u8"),
    "\u{feff}#EXTM3U\r\nlists/inner.M3U\r\n",
  )
  .unwrap();
  fs::write(nested.join("inner.M3U"), format!(
    "#EXTINF:7,Ignored\n../first song.wav\n\n../outer.m3u8\n{file_uri}\nhttps://example.org/demo\n"
  )).unwrap();
  assert_eq!(
    expand(&[location(&root.join("outer.m3u8"))], &Value::Null),
    [track.clone(), track, "https://example.org/demo".into()]
  );
}

#[test]
fn settings_cycles_stop_but_duplicate_tracks_survive() {
  let dir = tempfile::tempdir().unwrap();
  let track = audio(dir.path(), "song.ogg");
  let playlists =
    json!({"favorites":[track,"other",track],"other":["favorites",null,5,"System_Audio"]});
  assert_eq!(
    expand(&["favorites".into()], &playlists),
    [track.clone(), SYSTEM_AUDIO.into(), track]
  );
}

#[test]
fn direct_stream_does_not_need_an_extractor() {
  let stream = "https://radio.example.org/music.mp3?a=%23&b=hello+world";
  let result = resolve(stream).unwrap();
  assert_eq!(result["title"], "music.mp3");
  assert_eq!(result["artist"], "radio.example.org");
  assert_eq!(result["audio_url"], stream);
  assert_eq!(
    expand(
      &[
        "".into(),
        "file:///missing.zz".into(),
        "ftp://host.invalid".into(),
        "https://".into(),
        stream.into()
      ],
      &Value::Null
    ),
    [stream]
  );
  assert!(resolve("--version").is_err());
}

#[cfg(unix)]
#[test]
fn symlink_loops_and_linked_folders_are_not_scanned() {
  let dir = tempfile::tempdir().unwrap();
  let root = dir.path();
  let file = audio(root, "a.mp3");
  std::os::unix::fs::symlink(root, root.join("loop")).unwrap();
  assert_eq!(
    expand(
      &[location(root), location(&root.join("loop"))],
      &Value::Null
    ),
    [file]
  );
}
