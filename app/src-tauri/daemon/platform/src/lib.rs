//! Sleep timer and idle-sleep inhibition for the experimental playback thread.
//! Constructing either object has no OS side effects.

use chrono::{DateTime, Local, NaiveTime, TimeDelta, TimeZone};
use serde_json::Value;

#[derive(Default)]
pub struct Timer {
  pending: Option<(DateTime<Local>, Action)>,
}

#[derive(Debug, PartialEq)]
enum Action {
  Stop,
  Sleep,
  Hibernate,
  Shutdown,
}

impl Action {
  fn selected(settings: &Value) -> Result<Self, String> {
    // A malformed or conflicting setting must not silently schedule a power action.
    let mut action = None;
    for (key, candidate) in [
      ("timer_stop", Self::Stop),
      ("timer_sleep", Self::Sleep),
      ("timer_hibernate", Self::Hibernate),
      ("timer_shut_down", Self::Shutdown),
    ] {
      if settings[key] == true && action.replace(candidate).is_some() {
        return Err("Select a single timer action".into());
      }
    }
    #[cfg(target_os = "macos")]
    if action == Some(Self::Hibernate) {
      return Err("Hibernation is unavailable on macOS".into());
    }
    Ok(action.unwrap_or(Self::Stop))
  }
}

/// Only an expired timer can produce this value. The player must stop
/// playback and release its idle inhibitor before consuming the action.
pub struct PowerAction(Action);

impl PowerAction {
  pub fn execute(self) -> Result<(), String> {
    match self.0 {
      Action::Stop => Ok(()),
      Action::Sleep => system_shutdown::sleep(),
      Action::Hibernate => system_shutdown::hibernate(),
      // system_shutdown::shutdown() on Windows adds EWX_FORCEIFHUNG.
      // Explicitly request a shutdown without force-closing applications.
      #[cfg(windows)]
      Action::Shutdown => {
        system_shutdown::shutdown_with_message("Music Caster sleep timer", 0, false)
      }
      #[cfg(not(windows))]
      Action::Shutdown => system_shutdown::shutdown(),
    }
    .map_err(|err| format!("Sleep timer action failed: {err}"))
  }
}

impl Timer {
  /// Arm one timer with the action chosen now. Settings changes after this
  /// call must not turn a stop-only timer into a shutdown request.
  pub fn set(&mut self, input: &str, settings: &Value) -> Result<String, String> {
    let input = input.trim();
    if input.eq_ignore_ascii_case("cancel") {
      self.pending = None;
      return Ok("timer cancelled".into());
    }

    let action = Action::selected(settings)?;
    let when = deadline(Local::now(), input).ok_or("Timer input is invalid")?;
    let display = when.format("%-I:%M %p").to_string();
    self.pending = Some((when, action));
    Ok(display)
  }

  /// Match GET /timer/ (Unix seconds or "0" if cancelled or inactive).
  pub fn get(&self) -> String {
    self.pending.as_ref().map_or_else(
      || "0".into(),
      |(when, _)| (when.timestamp_millis() as f64 / 1000.0).to_string(),
    )
  }

  pub fn expired(&mut self) -> Option<PowerAction> {
    self.expired_at(Local::now())
  }

  fn expired_at(&mut self, now: DateTime<Local>) -> Option<PowerAction> {
    self
      .pending
      .take_if(|(when, _)| *when <= now)
      .map(|(_, action)| PowerAction(action))
  }
}

fn deadline<T: TimeZone>(now: DateTime<T>, input: &str) -> Option<DateTime<T>> {
  if input.bytes().all(|b| b.is_ascii_digit()) {
    let minutes = input.parse::<i64>().ok()?;
    return now.checked_add_signed(TimeDelta::try_minutes(minutes)?);
  }

  let clock = input.to_ascii_uppercase();
  let (digits, period) = if let Some(time) = clock.strip_suffix("PM") {
    (time.trim_end(), Some(12))
  } else if let Some(time) = clock.strip_suffix("AM") {
    (time.trim_end(), Some(0))
  } else {
    (clock.as_str(), None)
  };
  let (hours, minutes) = digits.split_once(':')?;
  if hours.len() > 2
    || minutes.len() != 2
    || !hours
      .bytes()
      .chain(minutes.bytes())
      .all(|b| b.is_ascii_digit())
  {
    return None;
  }
  let hour = hours.parse::<u32>().ok()?;
  let minute = minutes.parse::<u32>().ok()?;
  // Keep Python's rolling 12-hour window for ambiguous clock times,
  // but honor explicit AM/PM and unambiguous 24-hour entries.
  let (hour, interval) = match period {
    Some(offset) if (1..=12).contains(&hour) => (hour % 12 + offset, 24),
    Some(_) => return None,
    None if (1..=12).contains(&hour) => (hour % 12, 12),
    None => (hour, 24),
  };
  let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
  let mut wall = now.date_naive().and_time(time);
  let current = now.naive_local();
  while wall <= current {
    wall = wall.checked_add_signed(TimeDelta::hours(interval))?;
  }
  // Do not guess which instant the user intended during a DST transition.
  now.timezone().from_local_datetime(&wall).single()
}

/// Own this on the playback thread. Windows associates the idle inhibitor
/// with the calling thread. Dropping the guard restores the previous state.
#[derive(Default)]
pub struct Inhibitor {
  playing: bool,
  guard: Option<keepawake::KeepAwake>,
}

impl Inhibitor {
  pub fn set_playing(&mut self, playing: bool) -> Result<(), String> {
    if playing != self.playing {
      // On systems without logind, report one error per playback transition
      // instead of reconnecting to the system bus on every player tick.
      self.playing = playing;
      self.guard = if playing {
        Some(
          keepawake::Builder::default()
            .idle(true)
            .app_name("Music Caster")
            .app_reverse_domain("ca.elijahlopez.music-caster")
            .reason("Music Caster is playing audio")
            .create()
            .map_err(|err| err.to_string())?,
        )
      } else {
        None
      };
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests;
