//! Read the same settings.json as the Python sidecar. A missing or invalid
//! opt-in must never enable the in-process daemon or cause a settings write.

use serde_json::{Value, json};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

pub struct ExperimentalSettings {
  path: PathBuf,
  values: Value,
}

const QUEUE_FLAGS: &[&str] = &[
  "persistent_queue",
  "populate_queue_startup",
  "smart_queue",
  "reversed_play_next",
  "show_queue_index",
  "queue_library",
  "shuffle",
];
const TIMER_FLAGS: &[&str] = &[
  "timer_shut_down",
  "timer_sleep",
  "timer_hibernate",
  "timer_stop",
];

fn read_enabled(path: &Path) -> io::Result<Option<Value>> {
  let bytes = match fs::read(path) {
    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
    result => result?,
  };
  let Ok(values) = serde_json::from_slice::<Value>(&bytes) else {
    return Ok(None);
  };
  Ok((values["experimental_features"] == true).then_some(values))
}

fn replace(path: &Path, values: &Value) -> io::Result<()> {
  let mut tmp = NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
  serde_json::to_writer_pretty(tmp.as_file_mut(), values)?;
  tmp.as_file().sync_all()?;
  tmp.persist(path)?;
  Ok(())
}

impl ExperimentalSettings {
  /// Only the literal JSON boolean true opts in. The Python settings file
  /// may contain keys unknown to this version, so keep the complete object.
  pub fn open(path: &Path) -> io::Result<Option<Self>> {
    let Some(mut values) = read_enabled(path)? else {
      return Ok(None);
    };
    let mut changed = false;
    if values["api_key"]
      .as_str()
      .is_none_or(|key| key.trim().is_empty())
    {
      values["api_key"] = json!(uuid::Uuid::new_v4().simple().to_string());
      changed = true;
    }
    // Fields required by Tauri's existing Settings::load on a minimal opt-in file.
    if !values["gui_exits_app"].is_boolean() {
      values["gui_exits_app"] = json!(false);
      changed = true;
    }
    if values["persistent_queue"] == true && values["populate_queue_startup"] == true {
      values["populate_queue_startup"] = json!(false);
      changed = true;
    }
    if changed {
      replace(path, &values)?;
    }
    Ok(Some(Self {
      path: path.into(),
      values,
    }))
  }

  pub fn values(&self) -> &Value {
    &self.values
  }

  pub fn api_key(&self) -> &str {
    self.values["api_key"].as_str().expect("validated on open")
  }

  pub fn volume(&self) -> f64 {
    self.values["volume"]
      .as_f64()
      .unwrap_or(20.0)
      .clamp(0.0, 100.0)
  }

  pub fn output_volume(&self) -> f64 {
    if self.values["muted"] == true {
      0.0
    } else {
      self.volume()
    }
  }

  /// Do not resurrect an opt-in, overwrite a changed API key or lose other
  /// fields if the user edits settings.json while the app is running.
  fn latest(&self) -> io::Result<Value> {
    read_enabled(&self.path)?
      .filter(|v| v["api_key"] == self.values["api_key"])
      .ok_or_else(|| io::Error::new(ErrorKind::PermissionDenied, "daemon configuration changed"))
  }

  pub fn still_enabled(&self) -> bool {
    self.latest().is_ok()
  }

  /// Pick up edits made while the player is running. A changed credential
  /// or an opt-out invalidates the current backend instead of being applied.
  pub fn reload(&mut self) -> io::Result<()> {
    self.values = self.latest()?;
    Ok(())
  }

  fn update(&mut self, edit: impl FnOnce(&mut Value)) -> io::Result<()> {
    let mut values = self.latest()?;
    edit(&mut values);
    replace(&self.path, &values)?;
    self.values = values;
    Ok(())
  }

  /// Accept only the settings exposed by the desktop controls. In particular
  /// a request cannot change the opt-in, secrets or a filesystem path.
  pub fn change(&mut self, key: &str, value: Value) -> io::Result<()> {
    let valid = match key {
      "volume" => value.as_f64().is_some_and(|n| (0.0..=100.0).contains(&n)),
      "repeat" => value.is_boolean() || value.is_null(),
      "muted" => value.is_boolean(),
      _ => (QUEUE_FLAGS.contains(&key) || TIMER_FLAGS.contains(&key)) && value.is_boolean(),
    };
    if !valid {
      return Err(io::Error::new(
        ErrorKind::InvalidInput,
        "invalid setting or value",
      ));
    }
    self.update(|v| {
      match key {
        "persistent_queue" => {
          v["populate_queue_startup"] = json!(false);
          if value == false {
            v["queues"] = json!({"done": [], "music": [], "next": []});
            v["position"] = json!(0);
          }
        }
        "populate_queue_startup" => v["persistent_queue"] = json!(false),
        _ if TIMER_FLAGS.contains(&key) && value == true => {
          for flag in TIMER_FLAGS {
            v[*flag] = json!(false);
          }
        }
        _ => {}
      }
      v[key] = value;
    })
  }

  pub fn select_device(&mut self, id: Option<&str>) -> io::Result<()> {
    self.update(|v| v["device"] = json!(id))
  }

  pub fn save_queue(&mut self, queues: Value, position: f64) -> io::Result<()> {
    if self.values["persistent_queue"] != true {
      return Ok(());
    }
    self.update(|v| {
      if v["persistent_queue"] == true {
        v["queues"] = queues;
        v["position"] = json!(position);
      }
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn default_does_not_touch_the_sidecar_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    assert!(ExperimentalSettings::open(&path).unwrap().is_none());
    assert!(!path.exists());
    for raw in [
      "{",
      "null",
      "{}",
      r#"{"experimental_features":false}"#,
      r#"{"experimental_features":"true"}"#,
      r#"{"experimental_features":1}"#,
      r#"{"experimental":true}"#,
    ] {
      fs::write(&path, raw).unwrap();
      assert!(ExperimentalSettings::open(&path).unwrap().is_none());
      assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
  }

  #[test]
  fn minimal_opt_in_gets_one_key_and_retains_external_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, r#"{"experimental_features":true}"#).unwrap();
    let mut s = ExperimentalSettings::open(&path).unwrap().unwrap();
    let key = s.api_key().to_owned();
    assert!(!key.is_empty());
    let mut disk = read_enabled(&path).unwrap().unwrap();
    disk["theme"] = json!({"future": "value"});
    replace(&path, &disk).unwrap();
    s.change("volume", json!(63)).unwrap();
    s.change("muted", json!(true)).unwrap();
    assert_eq!(s.volume(), 63.0);
    assert_eq!(s.output_volume(), 0.0);
    let s = ExperimentalSettings::open(&path).unwrap().unwrap();
    assert_eq!(s.api_key(), key);
    assert_eq!(s.values()["theme"], disk["theme"]);
  }

  #[test]
  fn updates_preserve_queue_and_timer_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(
      &path,
      r#"{"experimental_features":true,"api_key":"existing"}"#,
    )
    .unwrap();
    let mut s = ExperimentalSettings::open(&path).unwrap().unwrap();
    assert_eq!(s.api_key(), "existing");
    for (k, v) in [
      ("experimental_features", json!(true)),
      ("api_key", json!("x")),
      ("volume", json!(101)),
      ("shuffle", json!(1)),
      ("repeat", json!("off")),
    ] {
      assert!(s.change(k, v).is_err());
    }
    s.change("timer_sleep", json!(true)).unwrap();
    s.change("timer_stop", json!(true)).unwrap();
    assert_eq!(s.values()["timer_sleep"], false);
    s.change("populate_queue_startup", json!(true)).unwrap();
    s.change("persistent_queue", json!(true)).unwrap();
    assert_eq!(s.values()["populate_queue_startup"], false);
    s.save_queue(json!({"music":["a"]}), 2.5).unwrap();
    assert_eq!(s.values()["position"], 2.5);
    s.change("persistent_queue", json!(false)).unwrap();
    s.save_queue(json!({"music":["a"]}), 5.0).unwrap();
    assert_eq!(s.values()["queues"]["music"], json!([]));
    assert_eq!(s.values()["position"], 0);
  }

  #[test]
  fn opting_out_blocks_late_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(&path, r#"{"experimental_features":true}"#).unwrap();
    let mut s = ExperimentalSettings::open(&path).unwrap().unwrap();
    fs::write(&path, "{}").unwrap();
    assert!(!s.still_enabled());
    assert!(s.change("volume", json!(20)).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
  }
}
