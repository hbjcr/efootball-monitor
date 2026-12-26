//! Update holdup: accumulated dead air in the stream you receive (opponent in P2P,
//! relay download in C-S) — time the other side's game-state updates failed to arrive
//! on schedule (held-and-released or cut), beyond one frame interval.
//!
//! Shared by both modes (fed from each mode's inbound game-packet timestamps), so the
//! overlay and summary report "update holdup" the same way whether the match is P2P or
//! client-server. It is a continuity measure, not latency (ping) and not input delay;
//! it describes the symptom (dead air), not the cause (that is the signatures' job).

use crate::util::Micros;
use std::collections::VecDeque;

const STALL_MS: i64 = 70; // inbound arrival gap counted as a holdup
const NOMINAL_MS: i64 = 18; // one frame interval (~1000/54); excess over this is held up
const WINDOW_US: Micros = 15_000_000; // live overlay value = holdup in the last 15 s

#[derive(Default)]
pub struct Holdup {
    enabled: bool,
    last_in_ts: Option<Micros>,
    recent: VecDeque<(Micros, i64)>,
    recent_ms: i64,
    total_ms: i64,
}

impl Holdup {
    pub fn reset(&mut self) {
        *self = Self {
            enabled: true,
            ..Self::default()
        };
    }

    /// Account one inbound game packet's arrival. A gap over STALL_MS since the
    /// previous one is a holdup; the excess beyond one frame is banked (live window
    /// and match total).
    pub fn on_inbound(&mut self, ts: Micros) {
        if !self.enabled {
            return;
        }
        self.prune(ts);
        if let Some(prev) = self.last_in_ts {
            let gap_ms = (ts - prev) / 1000;
            if gap_ms > STALL_MS {
                let excess = (gap_ms - NOMINAL_MS).max(0);
                self.total_ms += excess;
                self.recent.push_back((ts, excess));
                self.recent_ms += excess;
            }
        }
        self.last_in_ts = Some(ts);
    }

    fn prune(&mut self, now: Micros) {
        while let Some(&(ts, ms)) = self.recent.front() {
            if now - ts > WINDOW_US {
                self.recent.pop_front();
                self.recent_ms -= ms;
            } else {
                break;
            }
        }
        if self.recent_ms < 0 {
            self.recent_ms = 0;
        }
    }

    /// Live overlay value: holdup within the last window (rises and falls).
    pub fn recent_ms(&self) -> i64 {
        self.recent_ms
    }
    /// Match total (monotonic) for the summary.
    pub fn total_ms(&self) -> i64 {
        self.total_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_excess_and_decays_after_window() {
        let mut h = Holdup::default();
        h.reset();
        h.on_inbound(0);
        h.on_inbound(120_000); // 120 ms gap => holdup of 120-18
        assert_eq!(h.total_ms(), 120 - NOMINAL_MS);
        assert_eq!(h.recent_ms(), 120 - NOMINAL_MS);
        // clean packets within the window keep it; one past the window ages it out.
        let mut ts = 120_000;
        while ts < 120_000 + WINDOW_US {
            ts += 60_000; // 60 ms < STALL, no new holdup
            h.on_inbound(ts);
        }
        assert_eq!(h.recent_ms(), 120 - NOMINAL_MS);
        ts += 60_000;
        h.on_inbound(ts);
        assert_eq!(h.recent_ms(), 0, "windowed holdup decays");
        assert_eq!(h.total_ms(), 120 - NOMINAL_MS, "total never falls");
    }

    #[test]
    fn disabled_counts_nothing() {
        let mut h = Holdup::default();
        h.on_inbound(0);
        h.on_inbound(200_000);
        assert_eq!(h.total_ms(), 0);
    }
}
