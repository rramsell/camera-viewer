//! An allowance that refills over time. New sign-ins share one rather than having one
//! per address because, behind Docker and Tailscale Serve, every client appears to
//! come from the same one. Devices that are signed in each have their own.

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Limiter {
    burst: f64,
    refill: Duration,
    state: Mutex<(f64, Instant)>,
}

impl Limiter {
    /// Allows `burst` uses at once, then one more every `refill`.
    pub fn new(burst: u32, refill: Duration) -> Self {
        Limiter {
            burst: f64::from(burst),
            refill,
            state: Mutex::new((f64::from(burst), Instant::now())),
        }
    }

    /// Ten wrong passwords at once, then two a minute.
    pub fn for_passwords() -> Self {
        Limiter::new(10, Duration::from_secs(30))
    }

    pub fn take(&self) -> bool {
        self.take_at(Instant::now())
    }

    fn take_at(&self, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap();
        let (left, updated) = *state;
        let gained =
            now.saturating_duration_since(updated).as_secs_f64() / self.refill.as_secs_f64();
        let left = (left + gained).min(self.burst);
        let allowed = left >= 1.0;
        *state = (if allowed { left - 1.0 } else { left }, now.max(updated));
        allowed
    }

    /// Returns a use that turned out not to count, such as a correct password.
    pub fn give_back(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = (state.0 + 1.0).min(self.burst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_a_burst_then_refills_slowly() {
        let l = Limiter::new(3, Duration::from_secs(10));
        let t = Instant::now();
        assert_eq!(
            [0; 5].map(|_| l.take_at(t)),
            [true, true, true, false, false]
        );
        assert!(!l.take_at(t + Duration::from_secs(9)));
        assert!(l.take_at(t + Duration::from_secs(11)));
        assert!(!l.take_at(t + Duration::from_secs(11)));
        let later = t + Duration::from_secs(1000);
        assert_eq!([0; 4].map(|_| l.take_at(later)), [true, true, true, false]);
    }

    #[test]
    fn given_back_uses_do_not_count() {
        let l = Limiter::new(1, Duration::from_secs(3600));
        for _ in 0..5 {
            assert!(l.take());
            l.give_back();
        }
        assert!(l.take());
        assert!(!l.take());
    }
}
