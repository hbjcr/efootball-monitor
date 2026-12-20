//! Full-resolution inter-arrival jitter of the inbound game stream.
//!
//! The ping graph smooths arrival timing into a per-second average and throws
//! the spread away. This keeps the spread, because that is where a *subtle*
//! throttle hides: one that holds packets for 30-70 ms (under the >70 ms "hold"
//! detector's radar) and then releases them in a catch-up burst. That shows as
//! raised jitter, a count of sub-hold "micro-stalls", and a slice of "bunched"
//! back-to-back arrivals — none of which move a smoothed average much.
//!
//! Timing only, so it works even though the packet payload is encrypted. It is
//! one-sided (the opponent's stream as it arrives at us), like everything a
//! single capture can see.

const NOMINAL_US: i64 = 18_518; // 1_000_000 / 54 pkt/s

/// A micro-stall: a gap longer than this but shorter than a full hold
/// (`MICRO_HI_US`) — i.e. a brief hold that stays under the hold detector.
/// Set well above ordinary jitter (a normal stream's p99 gap is ~22-35 ms) so
/// this counts deliberate-looking brief holds, not routine network texture.
const MICRO_LO_US: i64 = 35_000; // ~2x nominal; clear of normal jitter
const MICRO_HI_US: i64 = 70_000;
/// A bunched arrival: a gap under half nominal — packets landing back-to-back,
/// the catch-up burst that follows a hold-and-release.
const BUNCH_US: i64 = NOMINAL_US / 2; // ~9.3 ms
/// Ignore absurd gaps (match paused / capture seam) so they don't dominate.
const SANE_MAX_US: i64 = 2_000_000;
/// Need at least this many samples in a period to report (a full minute at
/// 54 pkt/s is ~3200; a partial first period can be short).
const MIN_SAMPLES: usize = 300;

#[derive(Default)]
pub struct Jitter {
    last_ts: Option<i64>,
    gaps: Vec<i64>, // inter-arrival gaps (us) this period
}

pub struct JitterSummary {
    pub jitter_ms: f64, // robust spread: p90 - p50 of gaps
    pub p99_ms: f64,    // tail gap
    pub micro_stalls: u32,
    pub bunch_pct: f64,
}

impl Jitter {
    /// Record one inbound game-packet arrival (timestamp in microseconds).
    pub fn on_in(&mut self, ts: i64) {
        if let Some(last) = self.last_ts {
            let g = ts - last;
            if g > 0 && g < SANE_MAX_US {
                self.gaps.push(g);
            }
        }
        self.last_ts = Some(ts);
    }

    /// Summarise the gaps accumulated since the last call and start a new period.
    /// Returns `None` (and still clears) if too few samples to be meaningful.
    pub fn take_period(&mut self) -> Option<JitterSummary> {
        let n = self.gaps.len();
        if n < MIN_SAMPLES {
            self.gaps.clear();
            return None;
        }
        let mut g = std::mem::take(&mut self.gaps);
        g.sort_unstable();
        let pct = |p: f64| g[(((n - 1) as f64) * p) as usize];
        let median = pct(0.50);
        let p90 = pct(0.90);
        let p99 = pct(0.99);
        let micro = g
            .iter()
            .filter(|&&x| (MICRO_LO_US..MICRO_HI_US).contains(&x))
            .count() as u32;
        let bunch = g.iter().filter(|&&x| x < BUNCH_US).count() as f64 * 100.0 / n as f64;
        Some(JitterSummary {
            jitter_ms: (p90 - median) as f64 / 1000.0,
            p99_ms: p99 as f64 / 1000.0,
            micro_stalls: micro,
            bunch_pct: bunch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(j: &mut Jitter, gaps_us: &[i64]) {
        let mut t = 1_000_000;
        j.on_in(t);
        for &g in gaps_us {
            t += g;
            j.on_in(t);
        }
    }

    #[test]
    fn clean_stream_has_low_jitter() {
        let mut j = Jitter::default();
        feed(&mut j, &vec![NOMINAL_US; 1000]);
        let s = j.take_period().unwrap();
        assert!(s.jitter_ms < 1.0, "jitter {}", s.jitter_ms);
        assert_eq!(s.micro_stalls, 0);
        assert!(s.bunch_pct < 1.0);
    }

    #[test]
    fn hold_and_release_shows_micro_stalls_and_bunching() {
        let mut j = Jitter::default();
        // 980 clean gaps, plus 20 cycles of a 40 ms hold followed by a 3 ms
        // catch-up burst — the sub-hold throttle signature.
        let mut gaps = vec![NOMINAL_US; 980];
        for _ in 0..20 {
            gaps.push(40_000); // micro-stall (28..70 ms)
            gaps.push(3_000); // bunched catch-up (<9.3 ms)
        }
        feed(&mut j, &gaps);
        let s = j.take_period().unwrap();
        assert_eq!(s.micro_stalls, 20, "micro-stalls {}", s.micro_stalls);
        assert!(s.bunch_pct > 1.5, "bunch {}", s.bunch_pct);
    }

    #[test]
    fn full_holds_are_not_counted_as_micro_stalls() {
        let mut j = Jitter::default();
        let mut gaps = vec![NOMINAL_US; 500];
        gaps.push(120_000); // a real >70 ms hold, not a micro-stall
        feed(&mut j, &gaps);
        let s = j.take_period().unwrap();
        assert_eq!(s.micro_stalls, 0);
    }

    #[test]
    fn short_period_returns_none() {
        let mut j = Jitter::default();
        feed(&mut j, &vec![NOMINAL_US; 50]);
        assert!(j.take_period().is_none());
    }

    #[test]
    fn absurd_gaps_are_ignored() {
        let mut j = Jitter::default();
        let mut gaps = vec![NOMINAL_US; 400];
        gaps.push(5_000_000); // capture seam / long pause
        feed(&mut j, &gaps);
        let s = j.take_period().unwrap();
        // the 5 s gap is dropped, so the tail stays sane
        assert!(s.p99_ms < 70.0, "p99 {}", s.p99_ms);
    }
}
