//! Pure 25-minute Pomodoro timer state.

use std::time::{Duration, Instant};

/// Standard Pomodoro focus session length (25 minutes).
pub const DURATION: Duration = Duration::from_secs(25 * 60);

/// Return the session duration used when starting a Pomodoro.
///
/// In debug builds only, `BARHUB_POMODORO_SECS` overrides `DURATION` for live testing.
pub fn duration() -> Duration {
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var("BARHUB_POMODORO_SECS") {
        if let Ok(secs) = raw.trim().parse::<u64>() {
            if secs > 0 {
                return Duration::from_secs(secs);
            }
        }
    }
    DURATION
}

/// Pure Pomodoro countdown state owned by the app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pomodoro {
    deadline: Option<Instant>,
}

impl Pomodoro {
    /// Start a new session when idle, or cancel the active session when running.
    pub fn toggle(&mut self, now: Instant) {
        if self.deadline.is_some_and(|end| end > now) {
            self.deadline = None;
        } else {
            self.deadline = Some(now + duration());
        }
    }

    /// Return the remaining time if a session is currently running and not yet expired.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        let end = self.deadline?;
        if end > now {
            Some(end.duration_since(now))
        } else {
            None
        }
    }

    /// Return `true` exactly once when the active session has reached its deadline,
    /// resetting the timer back to idle.
    pub fn take_finished(&mut self, now: Instant) -> bool {
        if let Some(end) = self.deadline {
            if now >= end {
                self.deadline = None;
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pomodoro_toggle_remaining_finished_once() {
        assert_eq!(DURATION, Duration::from_secs(25 * 60));

        let t0 = Instant::now();
        let mut p = Pomodoro::default();
        assert_eq!(p.remaining(t0), None);
        assert!(!p.take_finished(t0));

        // Start session.
        p.toggle(t0);
        let len = duration();
        assert_eq!(p.remaining(t0), Some(len));
        assert_eq!(
            p.remaining(t0 + Duration::from_secs(1)),
            Some(len - Duration::from_secs(1))
        );
        assert!(!p.take_finished(t0 + len - Duration::from_secs(1)));

        // Reaches deadline -> remaining is None, take_finished returns true once and resets.
        let end = t0 + len;
        assert_eq!(p.remaining(end), None);
        assert!(p.take_finished(end));
        assert!(!p.take_finished(end));
        assert!(!p.take_finished(end + Duration::from_secs(60)));
        assert_eq!(p.remaining(end), None);

        // Start again, then cancel mid-session -> never finishes.
        let t1 = end + Duration::from_secs(5);
        p.toggle(t1);
        assert_eq!(p.remaining(t1), Some(len));
        p.toggle(t1 + Duration::from_secs(10));
        assert_eq!(p.remaining(t1 + Duration::from_secs(10)), None);
        assert!(!p.take_finished(t1 + len + Duration::from_secs(10)));
    }
}
