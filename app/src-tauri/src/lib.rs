// this hides the console for Windows release builds
#![cfg_attr(
  all(not(debug_assertions), target_os = "windows"),
  windows_subsystem = "windows"
)]

use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{self, Emitter, Manager};
use tauri_plugin_store;
use tauri_plugin_window_state;

mod api;
mod daemon;
mod db;
mod settings;
mod sidecar_utils;
mod tray_icon;
mod utils;

use api::{DaemonStatus, PlayerStatus, *};
use tray_icon::{TrayState, create_tray_icon, tray_update_lang};
use utils::long_running_thread;

use crate::sidecar_utils::{MusicCasterDaemon, SidecarProcess};

fn read_port_from_pid_file(pid_file: PathBuf) -> u16 {
  if let Ok(content) = fs::read_to_string(&pid_file) {
    let mut lines = content.lines();
    lines.next();
    if let Some(port_line) = lines.next() {
      if let Ok(port) = port_line.trim().parse::<u16>() {
        return port;
      }
    }
  }
  2001
}

#[derive(Clone, Serialize)]
struct SingleInstancePayload {
  args: Vec<String>,
  cwd: String,
}

#[cfg(target_os = "linux")]
pub struct DbusState(Mutex<Option<dbus::blocking::SyncConnection>>);

/// Extract the file paths passed on the command line (e.g. by opening files from the file explorer).
/// The first argument is the executable, flags and deep links are skipped, and relative paths are
/// resolved against `cwd` because the launching instance's working directory may differ from ours.
fn file_args(args: &[String], cwd: &str) -> Vec<String> {
  args
    .iter()
    .skip(1)
    .filter(|arg| !arg.starts_with('-') && !arg.starts_with("music-caster:"))
    .map(|arg| {
      let path = PathBuf::from(arg);
      if path.is_absolute() {
        path
      } else {
        PathBuf::from(cwd).join(path)
      }
    })
    .filter(|path| path.exists())
    .map(|path| path.to_string_lossy().into_owned())
    .collect()
}

/// Play `uris` once the daemon is reachable. When Music Caster was launched by opening a file, the
/// daemon is still starting, so wait for the player state poll to report that it is running.
fn play_uris_when_ready(app_handle: tauri::AppHandle, uris: Vec<String>) {
  if uris.is_empty() {
    return;
  }
  tauri::async_runtime::spawn(async move {
    let daemon_state = app_handle.state::<DaemonState>();
    let mut attempts = 0;
    while !daemon_state.read().await.is_running {
      attempts += 1;
      if attempts > 240 {
        log::error!("Daemon did not start in time; could not play {:?}", uris);
        return;
      }
      tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
    }
    log::info!("Playing files from command line: {:?}", uris);
    let options = api::PlayUrisOptions {
      uris: Some(uris),
      ..Default::default()
    };
    if let Err(e) = api_play_uris(daemon_state, options).await {
      log::error!("Failed to play files from command line: {}", e);
    }
  });
}

#[tauri::command]
fn process_file(filepath: String) -> String {
  log::info!("Processing file: {}", filepath);
  "Hello from Rust!".into()
}

#[tauri::command]
fn is_minimized_start() -> bool {
  std::env::args().any(|arg| arg == "--minimized" || arg == "-m")
}

fn start_music_caster_daemon(app_handle: &tauri::AppHandle) -> Result<(), String> {
  let app_data_dir = app_handle
    .path()
    .app_data_dir()
    .map_err(|e| format!("Failed to get app data directory: {}", e))?;

  std::fs::create_dir_all(&app_data_dir)
    .map_err(|e| format!("Failed to create app data directory: {}", e))?;

  let pid_file = app_data_dir.join("music_caster.pid");

  if pid_file.exists() {
    let _ = fs::remove_file(&pid_file);
  }

  let process = SidecarProcess::<MusicCasterDaemon>::new(&app_handle)?;

  app_handle.manage(process);

  let app_handle_clone = app_handle.clone();
  let pid_file_clone = pid_file.clone();
  tauri::async_runtime::spawn(async move {
    loop {
      tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;

      if pid_file_clone.exists() {
        let port = read_port_from_pid_file(pid_file_clone);
        if let Some(daemon_state) = app_handle_clone.try_state::<DaemonState>() {
          daemon_state.write().await.port = port;
          log::info!("[Music Caster] Updated port to: {}", port);
        }
        break;
      }
    }
  });

  Ok(())
}

#[cfg(target_os = "linux")]
unsafe fn webkit_hidpi_workaround() {
  // See: https://github.com/spacedriveapp/spacedrive/issues/1512#issuecomment-1758550164
  std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
}

#[cfg(target_os = "windows")]
fn set_windows_app_user_model_id() {
  use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

  // This must match the installer shortcut property. Keeping the process identity independent of
  // the MSI ProductCode lets Windows reconnect an existing taskbar pin after a major upgrade.
  let app_id: Vec<u16> = "ca.elijahlopez.music-caster\0".encode_utf16().collect();
  unsafe {
    SetCurrentProcessExplicitAppUserModelID(app_id.as_ptr());
  }
}

unsafe fn main_prelude() {
  #[cfg(target_os = "linux")]
  webkit_hidpi_workaround();
  #[cfg(target_os = "windows")]
  set_windows_app_user_model_id();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  // SAFETY: running on single thread
  unsafe {
    main_prelude();
  }

  // only reassigned in debug builds, where the webview target is added
  #[allow(unused_mut)]
  let mut log_builder = tauri_plugin_log::Builder::new()
    // the default targets are [Stdout, LogDir { file_name: None }] and `target()` appends,
    // so without clearing we'd also write a duplicate "<product name>.log"
    .clear_targets()
    .target(tauri_plugin_log::Target::new(
      tauri_plugin_log::TargetKind::Stdout,
    ))
    .target(tauri_plugin_log::Target::new(
      tauri_plugin_log::TargetKind::LogDir {
        file_name: Some("logs".to_string()),
      },
    ))
    // mirror the daemon's Python logging format (local time, comma before milliseconds) so both
    // logs read alike: `2026-08-12 21:07:34,046 INFO (4670) <module>(): message`.
    // chrono over `time` because `time::OffsetDateTime::now_local()` fails (and silently falls
    // back to UTC) in multi-threaded processes on unix.
    .format(|out, message, record| {
      out.finish(format_args!(
        "{} {} ({}) {}(): {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f"),
        record.level(),
        record.line().unwrap_or(0),
        record.target(),
        message
      ))
    });
  #[cfg(debug_assertions)]
  {
    log_builder = log_builder.target(tauri_plugin_log::Target::new(
      tauri_plugin_log::TargetKind::Webview,
    ));
  }

  // main window should be invisible to allow either the setup delay or the plugin to show the window
  tauri::Builder::default()
    .plugin(tauri_plugin_deep_link::init())
    .plugin(tauri_plugin_autostart::Builder::new().build())
    .plugin(
      tauri_plugin_sql::Builder::default()
        .add_migrations("sqlite:music_caster.db", db::get_migrations())
        .build(),
    )
    .plugin(log_builder.build())
    .plugin(tauri_plugin_opener::init())
    .plugin(tauri_plugin_store::Builder::new().build())
    .plugin(tauri_plugin_updater::Builder::new().build())
    .plugin(tauri_plugin_process::init())
    .plugin(tauri_plugin_dialog::init())
    .plugin(tauri_plugin_os::init())
    .plugin(tauri_plugin_notification::init())
    .plugin(tauri_plugin_shell::init())
    .plugin(tauri_plugin_fs::init())
    .plugin(tauri_plugin_http::init())
    .invoke_handler(tauri::generate_handler![
      tray_update_lang,
      process_file,
      is_minimized_start,
      api_is_running,
      api_activate,
      api_get_devices,
      api_change_device,
      api_play,
      api_pause,
      api_stop,
      api_seek,
      api_next,
      api_prev,
      api_toggle_repeat,
      api_toggle_shuffle,
      api_get_state,
      api_prepare_update_playback,
      api_clear_update_playback,
      api_play_uris,
      api_exit,
      api_exit_app,
      api_change_setting,
      api_set_volume,
      api_refresh_devices,
      api_rescan_library,
      api_set_timer,
      api_get_timer,
      api_cancel_timer,
      api_get_file_url,
      api_get_stream_url,
      api_get_album_art_url,
      api_get_web_url,
      api_modify_queue,
      api_get_metadata,
      api_set_metadata,
      api_search_artwork,
      api_read_artwork,
      settings::api_get_settings
    ])
    // allow only one instance and propagate args and cwd to existing instance
    .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
      play_uris_when_ready(app.clone(), file_args(&args, &cwd));
      app
        .emit("newInstance", SingleInstancePayload { args, cwd })
        .unwrap();
    }))
    .plugin(tauri_plugin_deep_link::init())
    // persistent storage with filesystem
    .plugin(tauri_plugin_store::Builder::default().build())
    // save window position and size between sessions
    // if you remove this, make sure to uncomment the mainWebview?.show line in TauriProvider.tsx
    .plugin(tauri_plugin_window_state::Builder::default().build())
    // custom setup code
    .setup(|app| {
      app.manage(PlayerState::new(PlayerStatus::new()));
      app.manage(DaemonState::new(DaemonStatus {
        port: 2001,
        is_running: false,
        api_key: None,
        embedded: false,
      }));
      app.manage(DevicesState::new(Vec::new()));
      app.manage(Mutex::new(TrayState::NotPlaying));
      app.manage(Mutex::new(settings::Settings::load(app.handle())));
      let _ = create_tray_icon(app.handle());

      // Validate the library after migrations have run, without delaying startup. Files may have
      // been moved or deleted while Music Caster was closed, so stale metadata is removed here.
      match app.path().app_data_dir() {
        Ok(app_data_dir) => {
          let database_path = app_data_dir.join("music_caster.db");
          tauri::async_runtime::spawn(async move {
            match db::remove_invalid_file_paths(database_path).await {
              Ok(removed) => log::info!(
                "Finished validating file metadata; removed {} invalid row(s)",
                removed
              ),
              Err(error) => log::error!("Failed to validate file metadata: {}", error),
            }
          });
        }
        Err(error) => log::error!("Could not locate database for validation: {}", error),
      }

      let app_handle = app.handle().clone();
      tauri::async_runtime::spawn(async move { long_running_thread(&app_handle).await });

      #[cfg(target_os = "linux")]
      app.manage(DbusState(Mutex::new(
        dbus::blocking::SyncConnection::new_session().ok(),
      )));

      // Start music caster daemon automatically after database is initialized
      let app_handle: tauri::AppHandle = app.handle().clone();
      let resume_after_update = sidecar_utils::update_resume_pending(&app_handle);
      let embedded = match daemon::start(&app_handle, resume_after_update) {
        Ok(started) => started,
        Err(error) => {
          log::error!("Embedded daemon unavailable, starting sidecar: {error}");
          false
        }
      };
      if !embedded {
        if let Err(e) = start_music_caster_daemon(&app_handle) {
          log::error!("Failed to start Music Caster daemon: {}", e);
        }
      }
      // An embedded server may have bound a different port. Never poll the
      // default port before backend selection has finished.
      tauri::async_runtime::spawn(api::poll_player_state(app_handle.clone()));

      // play any files Music Caster was opened with (e.g. double-clicked in the file explorer)
      let args: Vec<String> = std::env::args().collect();
      let cwd = std::env::current_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
      if !resume_after_update && !embedded {
        play_uris_when_ready(app.handle().clone(), file_args(&args, &cwd));
      }

      #[cfg(desktop)]
      {
        use tauri_plugin_autostart::MacosLauncher;
        use tauri_plugin_autostart::ManagerExt;

        let _ = app.handle().plugin(tauri_plugin_autostart::init(
          MacosLauncher::LaunchAgent,
          Some(vec!["--minimized"]),
        ));

        // Get the autostart manager
        let autostart_manager = app.autolaunch();
        // Enable autostart
        let _ = autostart_manager.enable();
        // Check enable state
        log::info!(
          "registered for autostart? {}",
          autostart_manager.is_enabled().unwrap()
        );
        // Disable autostart
        let _ = autostart_manager.disable();
      }

      // Register global media-key shortcuts (migrated from the pynput listener in the daemon).
      // Each shortcut forwards the corresponding action to the daemon via the HTTP API.
      #[cfg(desktop)]
      {
        use tauri_plugin_global_shortcut::{
          Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState,
        };

        let play_pause = Shortcut::new(None, Code::MediaPlayPause);
        let next = Shortcut::new(None, Code::MediaTrackNext);
        let prev = Shortcut::new(None, Code::MediaTrackPrevious);
        let stop = Shortcut::new(None, Code::MediaStop);
        // Ctrl + Alt + Shift + M opens the main window
        let activate = Shortcut::new(
          Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
          Code::KeyM,
        );

        if let Err(e) = app.handle().plugin(
          tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |app, shortcut, event| {
              if event.state() != ShortcutState::Pressed {
                return;
              }
              let app = app.clone();
              if shortcut == &play_pause {
                // Toggle: pause if playing, otherwise resume/play
                let tray_state = app.state::<Mutex<TrayState>>().lock().unwrap().clone();
                tauri::async_runtime::spawn(async move {
                  let state = app.state::<DaemonState>();
                  match tray_state {
                    TrayState::Playing => {
                      let _ = crate::api::api_pause(state).await;
                    }
                    _ => {
                      let _ = crate::api::api_play(state).await;
                    }
                  }
                });
              } else if shortcut == &next {
                tauri::async_runtime::spawn(async move {
                  let _ = crate::api::api_next(app.state::<DaemonState>(), 1, false).await;
                });
              } else if shortcut == &prev {
                tauri::async_runtime::spawn(async move {
                  let _ = crate::api::api_prev(app.state::<DaemonState>(), 1, false).await;
                });
              } else if shortcut == &stop {
                tauri::async_runtime::spawn(async move {
                  let _ = crate::api::api_stop(app.state::<DaemonState>()).await;
                });
              } else if shortcut == &activate {
                tauri::async_runtime::spawn(async move {
                  let _ = crate::api::api_activate(app.state::<DaemonState>()).await;
                });
              }
            })
            .build(),
        ) {
          log::error!("Failed to register global shortcut plugin: {}", e);
        } else {
          let gs = app.global_shortcut();
          for shortcut in [play_pause, next, prev, stop, activate] {
            if let Err(e) = gs.register(shortcut) {
              log::error!("Failed to register global shortcut {:?}: {}", shortcut, e);
            }
          }
        }
      }

      // Handle window visibility based on --minimized flag
      let is_minimized = std::env::args().any(|arg| arg == "--minimized" || arg == "-m");
      if let Some(window) = app.get_webview_window("main") {
        if is_minimized {
          log::info!("hiding window because app was started --minimized");
          let _ = window.hide();
        } else {
          log::info!("showing main window on startup");
          let _ = window.show();
        }
      }

      Ok(())
    })
    .build(tauri::generate_context!())
    .expect("error while building tauri application")
    .run(|app_handle, event| match event {
      tauri::RunEvent::ExitRequested { .. } => {
        if let Some(main_window) = app_handle.get_webview_window("main") {
          let _ = main_window.hide();
        }
        if let Some(daemon) = app_handle.try_state::<daemon::Embedded>() {
          daemon.shutdown();
        }
        if let Some(child) = app_handle.try_state::<Mutex<SidecarProcess<MusicCasterDaemon>>>() {
          let app_clone = app_handle.clone();
          tauri::async_runtime::spawn(async move {
            let _ = crate::api::api_exit(app_clone.state::<DaemonState>()).await;
          });
          let _ = child.inner().lock().unwrap().kill();
        }
      }
      tauri::RunEvent::WindowEvent {
        label,
        event: tauri::WindowEvent::CloseRequested { api, .. },
        ..
      } => {
        if label == "main" {
          let gui_exits_app = app_handle
            .state::<Mutex<settings::Settings>>()
            .lock()
            .unwrap()
            .gui_exits_app;
          if !gui_exits_app {
            api.prevent_close();
            if let Some(window) = app_handle.get_webview_window(&label) {
              let _ = window.hide();
            }
          }
        }
      }
      _ => {}
    });
}

// useful crates
// https://crates.io/crates/directories for getting common directories
