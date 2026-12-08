//! A transfer's rate as an exponentially weighted moving average, and the time left at it.
use std::time::{Duration, Instant};

/// How quickly the rate follows a change: about two thirds of the way in this time.
const SMOOTHING: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub(super) struct Rate {
    last: Option<(Instant, u64)>,
    bytes_per_second: f64,
    /// Whether a first sample set the rate, which the average then smooths.
    primed: bool,
}

impl Rate {
    /// Records that `done` bytes were done at `now`, and returns the smoothed rate. A count
    /// below the last one, as after a restart, starts a new baseline.
    pub(super) fn update(&mut self, now: Instant, done: u64) -> u64 {
        match self.last {
            Some((at, before)) if done >= before => {
                let elapsed = now.saturating_duration_since(at).as_secs_f64();
                if elapsed > 0.0 {
                    let sample = (done - before) as f64 / elapsed;
                    let weight = if self.primed {
                        1.0 - (-elapsed / SMOOTHING.as_secs_f64()).exp()
                    } else {
                        1.0
                    };
                    self.bytes_per_second += weight * (sample - self.bytes_per_second);
                    self.primed = true;
                    self.last = Some((now, done));
                }
            }
            _ => self.last = Some((now, done)),
        }
        self.bytes_per_second as u64
    }

    /// The time `remaining` bytes take at the current rate, once there is one.
    pub(super) fn eta(&self, remaining: u64) -> Option<Duration> {
        (self.bytes_per_second >= 1.0)
            .then(|| Duration::from_secs_f64(remaining as f64 / self.bytes_per_second))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_follows_a_steady_flow_and_a_change_within_a_few_seconds() {
        let start = Instant::now();
        let mut rate = Rate::default();
        let mut done = 0;
        let mut value = rate.update(start, done);
        for tenth in 1..=100 {
            done += 100_000;
            value = rate.update(start + Duration::from_millis(tenth * 100), done);
        }
        // 1 MB/s for 10 s: the average has converged.
        assert!((990_000..=1_000_000).contains(&value), "{value}");
        assert_eq!(rate.eta(5_000_000).map(|eta| eta.as_secs()), Some(5));
        // The flow halves; after one smoothing period the rate moved most of the way.
        for tenth in 101..=130 {
            done += 50_000;
            value = rate.update(start + Duration::from_millis(tenth * 100), done);
        }
        assert!((650_000..=700_000).contains(&value), "{value}");
        // A restart counts from a new baseline instead of a negative rate.
        assert_eq!(rate.update(start + Duration::from_secs(14), 0), value);
    }

    #[test]
    fn eta_waits_for_a_rate() {
        let mut rate = Rate::default();
        rate.update(Instant::now(), 10);
        assert_eq!(rate.eta(100), None);
    }
}
