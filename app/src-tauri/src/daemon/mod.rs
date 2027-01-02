//! In-process backend. Desktop commands keep using the same API in either mode.

mod media;
mod output;
mod player;

use crate::api::DaemonState;
use mc_server::{Config, Reply, Request};
use mc_settings::ExperimentalSettings;
use std::{
  net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket},
  path::Path,
  sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
  },
  time::{Duration, Instant},
};
use tauri::Manager;
use tokio::sync::oneshot;

use media::Library;
use player::Player;

type Response = Result<Reply, String>;
type Command = (Request, oneshot::Sender<Response>);

pub(super) struct Embedded {
  stopping: Arc<AtomicBool>,
  shutdown: Mutex<Option<oneshot::Sender<()>>>,
  finished: Mutex<mpsc::Receiver<()>>,
}

impl Embedded {
  pub fn shutdown(&self) {
    self.stopping.store(true, Ordering::Release);
    if let Some(tx) = self.shutdown.lock().unwrap().take() {
      let _ = tx.send(());
      // Give the owner time to checkpoint and stop the output, but never
      // block the desktop exit indefinitely on a network stream.
      let _ = self
        .finished
        .lock()
        .unwrap()
        .recv_timeout(Duration::from_secs(2));
    }
  }
}

fn lan_address() -> Option<Ipv4Addr> {
  // As in get_ipv4 in utils.py, ask the OS for a route. No packet is sent.
  let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
  socket.connect((Ipv4Addr::new(192, 168, 1, 2), 1)).ok()?;
  match socket.local_addr().ok()?.ip() {
    IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => Some(ip),
    _ => None,
  }
}

fn bind(address: Ipv4Addr, preferred: u16) -> std::io::Result<TcpListener> {
  TcpListener::bind((address, preferred)).or_else(|_| TcpListener::bind((address, 0)))
}

pub(super) fn start(app: &tauri::AppHandle, resume: bool) -> Result<bool, String> {
  let path = crate::settings::Settings::path(app);
  let Some(settings) = ExperimentalSettings::open(Path::new(&path)).map_err(|e| e.to_string())?
  else {
    return Ok(false);
  };
  let lan = lan_address();
  let address = if lan.is_some() {
    Ipv4Addr::UNSPECIFIED
  } else {
    Ipv4Addr::LOCALHOST
  };
  let listener = bind(address, 2001).map_err(|e| e.to_string())?;
  let port = listener.local_addr().map_err(|e| e.to_string())?.port();
  let config = Config::new(settings.api_key().into(), lan, port);
  // tauri-plugin-sql resolves relative SQLite URLs in app_config_dir.
  let database = app
    .path()
    .app_config_dir()
    .map_err(|e| e.to_string())?
    .join("music_caster.db");
  let library = Library::new(database, settings.values());
  let (commands, pending) = mpsc::sync_channel::<Command>(64);
  let (shutdown, stop_server) = oneshot::channel();
  let (done, finished) = mpsc::channel();
  let stopping = Arc::new(AtomicBool::new(false));
  let worker_stopping = stopping.clone();
  let worker_app = app.clone();
  let worker_config = config.clone();
  let worker_library = library.clone();
  let api_key = settings.api_key().to_owned();
  let state = app.state::<DaemonState>();
  let mut status = state.try_write().map_err(|e| e.to_string())?;
  std::thread::Builder::new()
    .name("Music Caster player".into())
    .spawn(move || {
      let mut player = Player::new(settings, worker_config, worker_library);
      player.startup(&worker_app, resume);
      let mut checked = Instant::now();
      while !worker_stopping.load(Ordering::Acquire) {
        if checked.elapsed() >= Duration::from_secs(1) {
          if !player.reload_settings() {
            // An external opt-out must stop serving and release audio even
            // if the user has not yet restarted Music Caster.
            log::info!("Experimental daemon disabled, switching to sidecar");
            // Release queued requests first. An in-flight desktop command
            // may hold a read lock on DaemonState until its response arrives.
            drop(pending);
            drop(player);
            switch_to_sidecar(&worker_app);
            return;
          }
          checked = Instant::now();
        }
        match pending.recv_timeout(Duration::from_millis(100)) {
          Ok((command, reply)) => {
            let result = match command {
              Request::Action(mc_server::Action::Activate) => {
                if let Some(window) = worker_app.get_webview_window("main") {
                  let _ = window.show();
                  let _ = window.set_focus();
                }
                Ok(Reply::Json(
                  serde_json::json!({"message":"activated main window"}),
                ))
              }
              Request::Exit => {
                let _ = reply.send(player.handle(Request::State));
                worker_app.exit(0);
                break;
              }
              command => player.handle(command),
            };
            let _ = reply.send(result);
          }
          Err(mpsc::RecvTimeoutError::Timeout) => {}
          Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        player.tick();
      }
      // Close the transport and flush any final checkpoint before signalling completion.
      drop(player);
      let _ = done.send(());
    })
    .map_err(|e| e.to_string())?;

  app.manage(Embedded {
    stopping,
    shutdown: Mutex::new(Some(shutdown)),
    finished: Mutex::new(finished),
  });
  status.port = port;
  status.api_key = Some(api_key);
  status.embedded = true;
  drop(status);
  log::info!("Starting experimental in-process daemon on port {port}");
  tauri::async_runtime::spawn(async move {
    let handler = move |request| dispatch(request, commands.clone(), library.clone());
    let result = mc_server::serve(listener, config, handler, async {
      let _ = stop_server.await;
    })
    .await;
    if let Err(e) = result {
      log::error!("Embedded HTTP server failed: {e}");
    }
  });
  Ok(true)
}

fn switch_to_sidecar(app: &tauri::AppHandle) {
  let state = app.state::<Embedded>();
  if let Some(tx) = state.shutdown.lock().unwrap().take() {
    let _ = tx.send(());
  }
  if state.stopping.load(Ordering::Acquire) {
    return;
  }
  {
    let state = app.state::<DaemonState>();
    let mut status = state.blocking_write();
    status.is_running = false;
    status.embedded = false;
    status.api_key = None;
    status.port = 0;
  }
  if let Err(error) = crate::start_music_caster_daemon(app) {
    log::error!("Could not start sidecar: {error}");
  }
}

async fn dispatch(
  command: Request,
  commands: mpsc::SyncSender<Command>,
  library: Library,
) -> Response {
  if library.stopped() {
    return Err("Daemon stopped".into());
  }
  match command {
    Request::Metadata(path) => library.metadata(path).await,
    Request::SetMetadata(data) => library.edit(data).await,
    Request::SearchArtwork { title, artist } => media::search_artwork(title, artist).await,
    Request::File { path, thumbnail } => library.file(path, thumbnail).await,
    Request::Capture => library.stream(),
    Request::RescanLibrary => {
      library.rescan();
      Ok(Reply::Text("true".into()))
    }
    _ => {
      let (reply, response) = oneshot::channel();
      commands
        .try_send((command, reply))
        .map_err(|_| "player unavailable")?;
      response.await.map_err(|_| "player stopped")?
    }
  }
}

#[cfg(test)]
mod tests;
