# Moving the daemon into Music Caster

The current desktop boundary is `src/api.rs`. The Tauri commands, player poller,
tray, media keys, file associations and update code all call the same HTTP API.
Keeping those responses compatible lets the React app and both backends share
one client. The existing SQL plugin still owns migrations. The Python daemon
must stay in the installer for the default path.

## Order of work

1. **Decide which backend owns the session.** Read the same app-data
   `settings.json` that Tauri passes to Python. Only `"experimental_features":
   true` selects Rust. A missing file, malformed JSON, missing flag, string,
   number or false selects Python. Preserve other keys and the API key when
   writing settings. Use serde_json, a same-directory temporary file and OS
   randomness via UUID v4. The Tauri store plugin uses a separate store.
2. **Build six independent libraries.** They can be reviewed in any order.
   Each is a Rust library with no process entry point. No branch in this
   group starts a daemon on its own. Three available worker slots permit
   two waves of three.
3. **Join the libraries in Tauri.** Bind the server before polling, use its
   actual port, and run a single owner for playback and queue mutations. Route
   slow scanning, network and file operations away from the UI. Restore
   version-matched update snapshots ahead of persistent queues and ordinary
   launch arguments. Shut down only the backend that started.
4. **Verify both modes before changing the default.** Check desktop playback,
   LAN and Cast behavior, OS integration and package dependencies on each
   target. Removing Python, the installer sidecar and its build jobs is a
   later release decision, after parity testing.

## Parallel work and dependency choices

| Branch | What the Python daemon does | Reuse and application-specific work |
| --- | --- | --- |
| `daemon/audio` | Local playback, pause, volume, seek, position, end of track and direct streams | [Rodio](https://docs.rs/rodio/latest/rodio/) uses CPAL and Symphonia. Avoid shipping another VLC runtime. Test decoder coverage and bounded streaming separately. |
| `daemon/cast` | Discover Cast devices and groups, switch output, load and control media, observe status | [mdns-sd](https://docs.rs/mdns-sd/latest/mdns_sd/) and [oxicast](https://docs.rs/oxicast/latest/oxicast/) handle discovery and the Cast protocol. Music Caster owns device IDs, queue continuity and media URLs. |
| `daemon/server` | Flask endpoints, LAN controls, artwork and seekable file transfers | [Axum](https://docs.rs/axum/latest/axum/) on Tauri's Tokio runtime and tower-http for range requests. Check LAN authorization separately from local desktop access. |
| `daemon/queue` | History, current track, explicit next-up tracks, remainder, repeat, shuffle and multi-row edits | Use Rust collections and random sampling. The three queues and visible row indices are Music Caster semantics that a generic audio playlist cannot preserve. |
| `daemon/library` | Read and edit tags and artwork, index the library, refresh the shared database | [Lofty](https://docs.rs/lofty/latest/lofty/) handles tag formats. Reuse [SQLx](https://docs.rs/sqlx/latest/sqlx/struct.SqliteConnection.html) and the app's existing SQLite schema. |
| `daemon/sources` | Expand files, folders, playlists and URLs into playable items | Reuse path traversal and URL parsing libraries. Keep playlist resolution, recursion limits, supported extensions and original queue identities explicit. Treat provider extraction and direct streams separately. |

## Review and acceptance

- Run standalone tests with `cargo test --manifest-path daemon/<component>/Cargo.toml`
  from `app/src-tauri`. Use temporary files, generated silence and mock
  transports. Never run a power action or control a real Cast device in CI.
- With the flag off, confirm the packaged Python process, PID file discovery,
  update handoff and exit still work. With it on, confirm a single in-process
  server, no sidecar launch and no dependency on the old PID file.
- Exercise the desktop's JSON shapes, queue row order, edits, position,
  repeat modes, tags, thumbnails, rescan, timer, device switch and persisted
  state. Check requests from an unrelated browser and another LAN device.
- Track codec differences, system audio capture, provider-specific URL
  resolution, artwork search, Discord, power management and platform-specific
  settings explicitly before retiring the sidecar. A successful build alone
  cannot establish parity for those features.
