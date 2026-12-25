//! Experimental: input echo lag in a client-server match.
//!
//! The relay's stream to us grows and shrinks with our own upload a fixed short
//! time after we send it: the size of each download packet correlates with the
//! size of the upload packet sent `lag` ms earlier, with one sharp peak. The
//! payload is encrypted, but sizes are not, so that lag can be measured without
//! decoding anything. Our reading is that the server relays our own inputs back
//! to us, which makes the lag the time from sending an input to getting it back:
//! the network round trip plus whatever the server adds.
//!
//! It complements the clock drift in `delay.rs`, which has an arbitrary origin and
//! says nothing about when inputs arrive. It does NOT show which simulation frame an input is
//! applied to, nor when the result reaches the screen, so a low echo does not
//! prove the game felt responsive.
//!
//! Method: over a sliding window, remove the slow trend of both size series
//! (dead balls, bundling), then correlate them at every lag from 0 to
//! [`MAX_LAG_US`]. A reading is only accepted when one peak clearly stands out;
//! menus, pauses and dead balls carry no input activity and give no reading. It must
//! also agree with the two windows before it.

use std::collections::VecDeque;

use crate::util::Micros;

/// Length of the correlation window, and how often it is evaluated.
const WINDOW_US: Micros = 20_000_000;
const STEP_US: Micros = 5_000_000;
/// Lags searched, and the resolution of the search.
const MAX_LAG_US: Micros = 1_500_000;
const LAG_STEP_US: Micros = 4_000;
/// Fewest downloads in a window (nominal is ~1080).
const MIN_PACKETS: usize = 600;
/// Packets each side of the moving average that removes the slow trend (~1 s).
const TREND_HALF: usize = 27;
/// Longer packets are control blocks (pause, substitutions, halftime), not play,
/// and are left out. During a pause both sides send one every ~10 s with a fixed
/// request-reply time of over a second, which would otherwise pass for an echo.
const MAX_LEN: u16 = 218;
/// Least spread (bytes) of the de-trended upload sizes: below it, no inputs.
const MIN_SPREAD: f64 = 4.0;
/// The peak must reach this correlation, and no lag further than `PEAK_GUARD_US`
/// away may reach more than `MAX_RIVAL` of it.
const MIN_CORR: f64 = 0.30;
const MAX_RIVAL: f64 = 0.65;
const PEAK_GUARD_US: Micros = 60_000;
/// A reading counts once the two windows before it agreed with it this closely.
/// Loading screens and restarts can line up by chance, but rarely three times in
/// a row at the same lag. A real change is reported two steps (10 s) later.
const CONFIRM_MS: i64 = 40;

/// Range of the readings over a period or match, in ms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EchoStats {
    pub median: i64,
    pub min: i64,
    pub max: i64,
    pub readings: usize,
}

/// Tracks the input echo lag for the current client-server match.
#[derive(Default)]
pub struct EchoTracker {
    up: VecDeque<(Micros, u16)>,
    dn: VecDeque<(Micros, u16)>,
    next_eval: Micros,
    /// What the last two windows showed, whether or not it was confirmed.
    candidates: [Option<i64>; 2],
    all: Vec<i64>,
    period: Vec<i64>,
}

impl EchoTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// A local -> server game packet of `udp_len` bytes.
    pub fn on_upload(&mut self, udp_len: u16, ts: Micros) {
        if udp_len > MAX_LEN {
            return;
        }
        self.up.push_back((ts, udp_len));
        // Uploads must also cover the longest lag before the window starts.
        let oldest = ts - WINDOW_US - MAX_LAG_US - 1_000_000;
        while self.up.front().is_some_and(|p| p.0 < oldest) {
            self.up.pop_front();
        }
    }

    /// A server -> local game packet of `udp_len` bytes. Returns a new reading in
    /// ms when a window has just been evaluated and shows a clear echo.
    pub fn on_download(&mut self, udp_len: u16, ts: Micros) -> Option<i64> {
        if udp_len > MAX_LEN {
            return None;
        }
        self.dn.push_back((ts, udp_len));
        while self.dn.front().is_some_and(|p| p.0 < ts - WINDOW_US) {
            self.dn.pop_front();
        }
        if self.next_eval == 0 {
            self.next_eval = ts + WINDOW_US + MAX_LAG_US;
        }
        if ts < self.next_eval {
            return None;
        }
        self.next_eval = ts + STEP_US;
        let now = self.measure();
        let before = self.candidates;
        self.candidates = [before[1], now];
        let lag = now?;
        if !before
            .iter()
            .all(|c| c.is_some_and(|c| (lag - c).abs() <= CONFIRM_MS))
        {
            return None;
        }
        self.all.push(lag);
        self.period.push(lag);
        Some(lag)
    }

    /// Whether the echo has been seen at all this match.
    pub fn have(&self) -> bool {
        !self.all.is_empty()
    }

    /// Statistics over the whole match.
    pub fn stats(&self) -> Option<EchoStats> {
        stats(&self.all)
    }

    /// Statistics since the last call, for the per-minute recap.
    pub fn take_period(&mut self) -> Option<EchoStats> {
        let s = stats(&self.period);
        self.period.clear();
        s
    }

    fn measure(&self) -> Option<i64> {
        if self.dn.len() < MIN_PACKETS || self.up.len() < MIN_PACKETS {
            return None;
        }
        let (tu, up) = detrend(&self.up);
        let (td, dn) = detrend(&self.dn);
        if spread(&up) < MIN_SPREAD {
            return None;
        }
        let n_lags = (MAX_LAG_US / LAG_STEP_US) as usize + 1;
        let corr: Vec<f64> = (0..n_lags)
            .map(|k| correlate(&tu, &up, &td, &dn, k as Micros * LAG_STEP_US))
            .collect();
        let best = (0..n_lags).max_by(|&a, &b| corr[a].total_cmp(&corr[b]))?;
        let peak = corr[best];
        let guard = (PEAK_GUARD_US / LAG_STEP_US) as usize;
        let rival = corr
            .iter()
            .enumerate()
            .filter(|(k, _)| k.abs_diff(best) > guard)
            .map(|(_, c)| c.abs())
            .fold(0.0, f64::max);
        // A maximum at lag 0 is an edge, not a peak: nothing returns instantly.
        if best == 0 || peak < MIN_CORR || rival > peak * MAX_RIVAL {
            return None;
        }
        // Weighted centre of the peak: finer than the step, steadier than the top.
        let lo = best.saturating_sub(6);
        let hi = (best + 6).min(n_lags - 1);
        let (mut num, mut den) = (0.0, 0.0);
        for (k, c) in corr.iter().enumerate().take(hi + 1).skip(lo) {
            let w = (c - peak / 2.0).max(0.0);
            num += w * k as f64;
            den += w;
        }
        Some((num / den * LAG_STEP_US as f64 / 1000.0).round() as i64)
    }
}

fn stats(v: &[i64]) -> Option<EchoStats> {
    let mut s = v.to_vec();
    s.sort_unstable();
    Some(EchoStats {
        median: *s.get(s.len() / 2)?,
        min: *s.first()?,
        max: *s.last()?,
        readings: s.len(),
    })
}

/// Splits a series into times and sizes, with a centred moving average removed.
fn detrend(p: &VecDeque<(Micros, u16)>) -> (Vec<Micros>, Vec<f64>) {
    let mut sum = Vec::with_capacity(p.len() + 1);
    sum.push(0.0);
    for &(_, l) in p {
        sum.push(sum[sum.len() - 1] + l as f64);
    }
    let sizes = p
        .iter()
        .enumerate()
        .map(|(i, &(_, l))| {
            let a = i.saturating_sub(TREND_HALF);
            let b = (i + TREND_HALF + 1).min(p.len());
            l as f64 - (sum[b] - sum[a]) / (b - a) as f64
        })
        .collect();
    (p.iter().map(|x| x.0).collect(), sizes)
}

fn spread(v: &[f64]) -> f64 {
    let n = v.len() as f64;
    let mean = v.iter().sum::<f64>() / n;
    (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt()
}

/// Correlation of each download with the last upload sent `lag` before it.
/// Both time lists are in capture order, so one forward pass is enough.
fn correlate(tu: &[Micros], up: &[f64], td: &[Micros], dn: &[f64], lag: Micros) -> f64 {
    let (mut n, mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut j = 0;
    for (&t, &y) in td.iter().zip(dn) {
        let sent = t - lag;
        while j + 1 < tu.len() && tu[j + 1] <= sent {
            j += 1;
        }
        if tu[j] > sent {
            continue;
        }
        let x = up[j];
        n += 1.0;
        sx += x;
        sy += y;
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
    }
    let var = (n * sxx - sx * sx) * (n * syy - sy * sy);
    if var <= 0.0 {
        0.0
    } else {
        (n * sxy - sx * sy) / var.sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOT: Micros = 18_518;

    /// Small deterministic generator, so the tests need no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) % n
        }
    }

    /// Plays `secs` of traffic. Each download carries the input activity we sent
    /// `lag(t)` earlier (if `echo`) plus the opponent's own independent activity.
    fn play(
        t: &mut EchoTracker,
        secs: i64,
        echo: bool,
        idle: bool,
        lag: impl Fn(Micros) -> Micros,
    ) -> Vec<(Micros, i64)> {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        let mut sent: Vec<u16> = Vec::new();
        let mut got = Vec::new();
        for k in 0..secs * 54 {
            let ts = 1_000_000 + k * SLOT;
            let mine = if idle { 0 } else { r.next(30) as u16 };
            sent.push(mine);
            t.on_upload(130 + mine, ts);
            // The relay answers half a slot out of phase with our sends.
            let td = ts + SLOT / 2;
            let theirs = r.next(30) as u16;
            let back = td - lag(td) - 1_000_000;
            let mine_back = if echo && back >= 0 {
                sent[(back / SLOT) as usize]
            } else {
                0
            };
            if let Some(ms) = t.on_download(120 + mine_back + theirs, td) {
                got.push((td, ms));
            }
        }
        got
    }

    #[test]
    fn measures_a_steady_echo() {
        for want in [40i64, 120, 700, 1200] {
            let mut t = EchoTracker::new();
            play(&mut t, 60, true, false, |_| want * 1000);
            let s = t.stats().expect("a clear echo must give readings");
            assert!(
                (s.median - want).abs() <= 19,
                "wanted ~{want} ms (within one slot), got {s:?}"
            );
        }
    }

    #[test]
    fn follows_an_echo_that_gets_slower() {
        let mut t = EchoTracker::new();
        let step = 1_000_000 + 60_000_000;
        let got = play(&mut t, 120, true, false, |ts| {
            if ts < step {
                40_000
            } else {
                300_000
            }
        });
        let early: Vec<_> = got.iter().filter(|g| g.0 < step).collect();
        let late: Vec<_> = got.iter().filter(|g| g.0 > step + WINDOW_US).collect();
        assert!(!early.is_empty() && early.iter().all(|g| g.1 < 65));
        assert!(!late.is_empty() && late.iter().all(|g| (g.1 - 300).abs() <= 19));
    }

    #[test]
    fn unrelated_streams_give_no_reading() {
        let mut t = EchoTracker::new();
        play(&mut t, 300, false, false, |_| 40_000);
        assert_eq!(t.stats(), None);
        assert!(!t.have());
    }

    #[test]
    fn a_single_odd_window_is_not_reported() {
        // One window that disagrees with its neighbours must not reach the stats.
        let mut t = EchoTracker::new();
        play(&mut t, 60, true, false, |_| 40_000);
        t.candidates[1] = Some(1064);
        let before = t.stats();
        let ts = t.next_eval;
        assert_eq!(t.on_download(130, ts), None);
        assert_eq!(t.stats(), before);
    }

    #[test]
    fn pause_control_blocks_are_not_an_echo() {
        // A pause: no inputs, but every 10 s our block is answered 1.2 s later.
        let mut t = EchoTracker::new();
        for k in 0..60 * 54i64 {
            let ts = 1_000_000 + k * SLOT;
            t.on_upload(if k % 540 == 0 { 900 } else { 125 }, ts);
            let reply = k % 540 == 65 || k % 540 == 66;
            t.on_download(if reply { 1000 } else { 113 }, ts + SLOT / 2);
        }
        assert_eq!(t.stats(), None);
    }

    #[test]
    fn no_inputs_give_no_reading() {
        let mut t = EchoTracker::new();
        play(&mut t, 60, true, true, |_| 40_000);
        assert_eq!(t.stats(), None);
    }

    #[test]
    fn period_is_cleared_but_the_match_is_not() {
        let mut t = EchoTracker::new();
        play(&mut t, 60, true, false, |_| 40_000);
        assert!(t.take_period().is_some());
        assert_eq!(t.take_period(), None);
        assert!(t.have());
    }
}
