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
2. **Build the components.** Nine libraries can be reviewed in parallel.
   The tenth task, supplementary codecs, builds on the audio branch. None
   of the libraries starts a daemon on its own. With three parallel workers,
   these ten tasks take at least four waves. This split also keeps concurrent
   edits out of the app's manifest, lockfile and startup code.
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
| `daemon/codecs` | Decode formats missing from the default Rodio registry | Depends on `daemon/audio`. Use installed FFmpeg and ffprobe for local Ogg Opus or WMA fallback. Keep Rodio as the output device. |
| `daemon/capture` | Cast system output without a microphone | CPAL supports WASAPI output loopback. On Linux, pactl and parec can address the playback monitor. Bound the stream and revoke its grant when stopped. |
| `daemon/platform` | Sleep timer, power actions and idle inhibition | chrono, keepawake and system_shutdown handle local time and platform APIs. Store the selected action when arming the timer. |
| `daemon/presence` | Publish playing or paused tracks only if the user enabled Discord | discord-rich-presence handles local IPC. Coalesce updates, keep IPC off the player thread and omit paths and URLs. |

## Trying the integration branch

1. Quit Music Caster. In the Tauri app-data directory, edit the existing
   `settings.json` and set `"experimental_features": true`. On Windows the
   directory is `%APPDATA%\ca.elijahlopez.music-caster`. Do not replace your
   other settings. A fresh installation can first run in Python mode.
2. Start the app. The log reports the in-process listener's actual port.
   Only the desktop process should own the player. The QR code opens a
   limited remote on a trusted private IPv4 network. The phone receives
   a session credential. The Cast receiver gets independent, short-lived
   audio and artwork URLs. These LAN connections use plaintext HTTP.
3. To return to Python, set the flag to false. The running player checks
   for opt-out and releases its resources before starting the sidecar.
   Enabling the Rust backend again requires a restart.

The app still needs the packaged Python binary at build time. For Linux
builds, install ALSA headers (`alsa-lib-devel` or `libasound2-dev`). Direct
HTTP streams use bounded buffering. Provider pages need a compatible
`yt-dlp` executable on PATH. The original provider URL stays in the queue.
FFmpeg helpers are optional. These tools are not bundled by this change.
The Rust artwork search uses [MusicBrainz](https://musicbrainz.org/doc/MusicBrainz_API)
and the [Cover Art Archive](https://musicbrainz.org/doc/Cover_Art_Archive/API).

### Remaining parity checks

- Try a phone, Cast device and speaker group on the same LAN. Check
  pause, seek, track completion, disconnect and device handoff. For
  loopback on Windows or Linux, select a receiver in **Device**, open
  **Stream a URL**, check the receiver name, then choose **Cast system
  audio**. This shares all computer sounds. Pause to stop. A queued
  entry, a deep link or a stale receiver selection cannot initiate capture.
- The remote provides basic playback controls. It does not expose the
  legacy web library, uploads, debug routes or arbitrary file requests.
  Test group discovery, external provider pages and the optional Discord
  client separately. There is no multi-item provider extraction, HLS player,
  Spotify or Deezer resolver. WMA tag editing is unavailable.
- Check the installer and updater on every supported architecture. A
  release without Python also needs a migration path for existing users,
  a decision about optional helpers and removal of the sidecar packaging.

## Review and acceptance

- From `app/src-tauri`, run `cargo test --workspace --locked` or use
  `cargo test -p mc-queue` for a single library. Device and external-tool
  smoke tests are opt-in with `-- --include-ignored`. Use temporary files, generated silence and mock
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
