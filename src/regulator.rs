//! Clock-regulation detector (the "sawtooth" / setpoint controller).
//!
//! Works for BOTH modes off the two send-clock *deviation* readouts
//! (`crate::delay::Phase::ms`): client-server (you vs server) and peer-to-peer
//! (you vs opp). The underlying cheat — periodically re-injecting one-sided delay
//! whenever the advantage decays back toward a setpoint — looks different in the
//! two modes at the *level* (a decaying sawtooth in P2P, a banking staircase in
//! C-S), but on the deviation gauge both are the same shape: repeated one-sided
//! spikes with the clocks quiet (converged) in between. That is what this detects.
//!
//! It is deliberately strict so "confirmed" never fires on ordinary jitter: a
//! cycle counts only when, after the clocks have gone quiet/converged, ONE side
//! spikes hard while the other stays flat; and confirmation needs several such
//! cycles consistently on the same side. Benign network trouble and engine
//! resyncs move both clocks and are irregular, so they do not qualify.

use crate::util::Micros;

const SPIKE_MS: i64 = 800; // one side's deviation this large = an injection step
const QUIET_MS: i64 = 250; // clocks within this of each other = converged/quiet (armed)
const ONESIDED: i64 = 3; // spiking side must be >= ONESIDED x the other side's |dev|
const MIN_SPACING_US: Micros = 6_000_000; // ignore spikes <6 s apart (one excursion)
const END_FRAC: i64 = 2; // spike ends when the dev falls below SPIKE_MS/END_FRAC
const CONFIRM_CYCLES: u32 = 4; // >= this many qualifying cycles => confirmed
const SIDE_CONSISTENCY: f64 = 0.7; // >= this fraction of spikes on one side
const STEP_MS: i64 = 300; // C-S ratchet: a drift rise this large = one banked step

#[derive(Default)]
pub struct Regulator {
    enabled: bool,
    armed: bool,        // clocks have been quiet/converged since the last spike
    in_spike: bool,     // currently inside a spike excursion
    cur_floor: i64,     // smallest gap seen while armed (the convergence trough)
    cur_peak: i64,      // largest spiking-side |dev| in the current spike
    cur_side_you: bool, // which side is spiking in the current excursion
    last_spike_us: Option<Micros>,
    cycles: u32,
    you_spikes: u32,   // spikes where YOUR clock moved (opp/server flat)
    other_spikes: u32, // spikes where the OTHER clock moved
    periods: Vec<i64>, // ms between consecutive spike onsets
    floors: Vec<i64>,  // gap at the quiet trough before each spike
    amps: Vec<i64>,    // spike peak |dev|
    // Ratchet mode (client-server LEVEL): track the plateau the drift steps up from.
    base: i64,
    have_base: bool,
}

impl Regulator {
    pub fn reset(&mut self, enabled: bool) {
        *self = Self {
            enabled,
            cur_floor: i64::MAX,
            ..Self::default()
        };
    }

    /// Feed the two current clock *deviations* (ms). `you` is the local client;
    /// `other` is the server (C-S) or the opponent (P2P). Call at a steady ~1 Hz.
    pub fn sample(&mut self, you: Option<i64>, other: Option<i64>, ts: Micros) {
        if !self.enabled {
            return;
        }
        let (Some(y), Some(o)) = (you, other) else {
            return;
        };
        let gap = (y - o).abs();
        let (mag_you, mag_other) = (y.abs(), o.abs());
        let big = mag_you.max(mag_other);
        let small = mag_you.min(mag_other);

        if self.in_spike {
            self.cur_peak = self.cur_peak.max(big);
            if big < SPIKE_MS / END_FRAC {
                // excursion over: bank its amplitude and look for the next trough.
                self.amps.push(self.cur_peak);
                self.in_spike = false;
                self.cur_floor = i64::MAX;
            }
            return;
        }

        // Quiet / converged: arm, and track how close the clocks got.
        if gap <= QUIET_MS {
            self.armed = true;
            self.cur_floor = self.cur_floor.min(gap);
        }

        // Spike onset: one side large, the other comparatively flat.
        let one_sided = big >= SPIKE_MS && small * ONESIDED <= big;
        if one_sided && self.armed {
            let spaced = self.last_spike_us.is_none_or(|t| ts - t >= MIN_SPACING_US);
            if spaced {
                self.cycles += 1;
                if let Some(t) = self.last_spike_us {
                    self.periods.push((ts - t) / 1000);
                }
                self.floors.push(if self.cur_floor == i64::MAX {
                    0
                } else {
                    self.cur_floor
                });
                if mag_you >= mag_other {
                    self.you_spikes += 1;
                    self.cur_side_you = true;
                } else {
                    self.other_spikes += 1;
                    self.cur_side_you = false;
                }
                self.last_spike_us = Some(ts);
                self.armed = false;
                self.in_spike = true;
                self.cur_peak = big;
            }
        }
    }

    fn side_consistent(&self) -> bool {
        let dom = self.you_spikes.max(self.other_spikes) as f64;
        self.cycles > 0 && dom / self.cycles as f64 >= SIDE_CONSISTENCY
    }

    /// Confirmed regulation: enough one-sided cycles, consistently on one side.
    pub fn confirmed(&self) -> bool {
        self.cycles >= CONFIRM_CYCLES && self.side_consistent()
    }

    /// Cycles counted so far (for the live overlay once a few have accrued).
    pub fn cycles(&self) -> u32 {
        self.cycles
    }

    /// Client-server ratchet mode: feed the drift LEVEL (ms) at ~1 Hz. The level
    /// banks upward over the match but DOES move down too (recoveries at stoppages
    /// / fairness re-measures), so it is not a clean converge→spike cycle. We count
    /// each persistent upward step of >= STEP_MS from the current plateau (the
    /// re-injections); a downward move just lowers the plateau so the next step is
    /// measured fresh. Same cycle/period/amp machinery drives the same indicators.
    pub fn sample_level(&mut self, level: Option<i64>, ts: Micros) {
        if !self.enabled {
            return;
        }
        let Some(l) = level else { return };
        if !self.have_base {
            self.base = l;
            self.have_base = true;
            return;
        }
        if l < self.base {
            self.base = l; // track down to the recovered floor
            return;
        }
        let rise = l - self.base;
        if rise >= STEP_MS {
            let spaced = self.last_spike_us.is_none_or(|t| ts - t >= MIN_SPACING_US);
            if spaced {
                self.cycles += 1;
                self.you_spikes += 1; // the victim's own delay is what banks
                if let Some(t) = self.last_spike_us {
                    self.periods.push((ts - t) / 1000);
                }
                self.floors.push(self.base);
                self.amps.push(rise);
                self.last_spike_us = Some(ts);
            }
            self.base = l; // new plateau, so a gradual ramp isn't recounted
        }
    }

    /// Whose clock is being driven: true = yours (P2P victim shape), false = the
    /// server/opponent side. Meaningful once there are cycles.
    pub fn driving_you(&self) -> bool {
        self.you_spikes >= self.other_spikes
    }

    fn median(v: &[i64]) -> i64 {
        if v.is_empty() {
            return 0;
        }
        let mut s = v.to_vec();
        s.sort_unstable();
        s[s.len() / 2]
    }

    pub fn period_ms(&self) -> i64 {
        Self::median(&self.periods)
    }
    pub fn floor_ms(&self) -> i64 {
        Self::median(&self.floors)
    }
    pub fn amp_ms(&self) -> i64 {
        Self::median(&self.amps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Drive a synthetic one-sided sawtooth: quiet (gap ~0) for ~20 s, then a
    // one-sided spike on `you` to ~3000 ms that decays, repeated.
    fn run_sawtooth(cycles: usize, period_s: i64, spike: i64) -> Regulator {
        let mut r = Regulator::default();
        r.reset(true);
        let mut ts: Micros = 0;
        for _ in 0..cycles {
            for _ in 0..(period_s - 4) {
                r.sample(Some(5), Some(0), ts); // quiet/converged
                ts += 1_000_000;
            }
            r.sample(Some(spike), Some(0), ts); // one-sided spike (you)
            ts += 1_000_000;
            r.sample(Some(spike / 2), Some(0), ts);
            ts += 1_000_000;
            r.sample(Some(spike / 5), Some(0), ts); // decaying back down
            ts += 1_000_000;
            r.sample(Some(100), Some(0), ts);
            ts += 1_000_000;
        }
        r
    }

    #[test]
    fn confirms_a_consistent_one_sided_sawtooth() {
        let r = run_sawtooth(6, 24, 3000);
        assert!(r.confirmed(), "6 clean one-sided cycles should confirm");
        assert_eq!(r.cycles(), 6);
        assert!(r.driving_you());
        assert!((r.period_ms() - 24_000).abs() < 2000, "period ~24s");
        assert!(r.amp_ms() >= 2000, "amplitude tracks the spike");
    }

    #[test]
    fn does_not_confirm_below_the_cycle_bar() {
        let r = run_sawtooth(3, 24, 3000);
        assert!(!r.confirmed(), "3 cycles is under the confirm threshold");
    }

    #[test]
    fn ignores_two_sided_wobble() {
        // Both clocks move together and no single side dominates: not regulation.
        let mut r = Regulator::default();
        r.reset(true);
        let mut ts: Micros = 0;
        for i in 0..200 {
            let v = if i % 10 == 0 { 1500 } else { 10 };
            r.sample(Some(v), Some(v), ts); // symmetric: gap stays ~0, never one-sided
            ts += 1_000_000;
        }
        assert!(
            !r.confirmed(),
            "symmetric movement is not a one-sided regulator"
        );
    }

    #[test]
    fn disabled_never_fires() {
        let mut r = Regulator::default();
        r.reset(false);
        for _ in 0..50 {
            r.sample(Some(3000), Some(0), 0);
        }
        assert!(!r.confirmed());
    }
}
