use super::*;
use chrono::Utc;
use serde_json::json;

// Tests consume timer results without invoking execute() or acquiring an OS inhibitor.
#[test]
fn relative_minutes_preserve_seconds() {
  let now = Utc.with_ymd_and_hms(2027, 1, 1, 23, 58, 59).unwrap();
  let expected = Utc.with_ymd_and_hms(2027, 1, 2, 0, 3, 59).unwrap();
  assert_eq!(deadline(now, "5"), Some(expected));
  assert_eq!(deadline(now, "0"), Some(now));
}

#[test]
fn bare_clock_uses_next_half_day_and_rolls_midnight() {
  let now = Utc.with_ymd_and_hms(2027, 1, 1, 13, 10, 1).unwrap();
  for (text, day, hour, minute) in [
    ("2:15", 1, 14, 15),
    ("12:01", 2, 0, 1),
    ("1:10", 2, 1, 10),
    ("13:10", 2, 13, 10),
    ("00:20", 2, 0, 20),
    ("2:15 AM", 2, 2, 15),
    ("2:15pm", 1, 14, 15),
    ("12:30PM", 2, 12, 30),
    ("12:30 am", 2, 0, 30),
  ] {
    let when = Utc.with_ymd_and_hms(2027, 1, day, hour, minute, 0).unwrap();
    assert_eq!(deadline(now, text), Some(when), "{text}");
  }
}

#[test]
fn invalid_replacement_keeps_original_deadline() {
  let mut timer = Timer::default();
  timer.set("45", &Value::Null).unwrap();
  let original = timer.get();
  assert!(original.parse::<f64>().unwrap() > Local::now().timestamp() as f64);
  for invalid in [
    "",
    ":",
    "24:00",
    "-1",
    "1:60",
    "1:2:3",
    "00:00 PM",
    "23:00 AM",
    "1.5",
    "9223372036854775807",
    "1:00 a",
  ] {
    assert!(timer.set(invalid, &Value::Null).is_err(), "{invalid}");
    assert_eq!(timer.get(), original);
  }
}

#[test]
fn expired_action_is_one_shot_and_frozen_at_arm_time() {
  let mut settings = json!({"timer_stop": true});
  let mut timer = Timer::default();
  assert_eq!(timer.get(), "0");
  assert!(timer.expired().is_none());
  timer.set("20", &settings).unwrap();
  settings["timer_stop"] = json!(false);
  settings["timer_shut_down"] = json!(true);
  let deadline = timer.pending.as_ref().unwrap().0;
  assert!(timer.expired_at(deadline - TimeDelta::seconds(1)).is_none());
  assert_eq!(timer.expired_at(deadline).unwrap().0, Action::Stop);
  assert!(timer.expired_at(deadline).is_none());
  assert_eq!(timer.get(), "0");

  timer.set("0", &settings).unwrap();
  assert_eq!(timer.expired().unwrap().0, Action::Shutdown);
  assert!(timer.expired().is_none());
}

#[test]
fn cancelling_disarms_pending_power_action() {
  let mut timer = Timer::default();
  timer.set("0", &json!({"timer_sleep": true})).unwrap();
  assert_eq!(
    timer.set(" Cancel ", &Value::Null).unwrap(),
    "timer cancelled"
  );
  assert!(timer.expired().is_none());
  assert_eq!(timer.get(), "0");
}

#[test]
fn only_valid_explicit_power_settings_are_honored() {
  for (key, action) in [
    ("timer_sleep", Action::Sleep),
    ("timer_shut_down", Action::Shutdown),
    ("timer_stop", Action::Stop),
    #[cfg(not(target_os = "macos"))]
    ("timer_hibernate", Action::Hibernate),
  ] {
    assert_eq!(Action::selected(&json!({(key):true})).unwrap(), action);
  }
  assert_eq!(Action::selected(&Value::Null).unwrap(), Action::Stop);
  assert_eq!(
    Action::selected(&json!({"timer_sleep":"true"})).unwrap(),
    Action::Stop
  );
  assert!(Action::selected(&json!({"timer_sleep":true,"timer_shut_down":true})).is_err());
  #[cfg(target_os = "macos")]
  assert!(Action::selected(&json!({"timer_hibernate":true})).is_err());
}
