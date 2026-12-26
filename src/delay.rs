//! Experimental: clock drift in a client-server match.
//!
//! eFootball client-server game packets carry obfuscated 16-bit counters behind
//! static XOR masks. The values count *down*, so the real number is
//! `0xFFFF - (raw ^ mask)`:
//!
//! | field                                  | direction        | bytes | mask     |
//! |----------------------------------------|------------------|-------|----------|
//! | client sequence                        | local  -> server | 20,21 | `0x0134` |
//! | server sequence, plus a fixed constant | server -> local  | 19,20 | `0x2480` |
//!
//! Both sides send one packet per tick at a fixed ~54 pkt/s, so the difference
//! between the two counters says how far the two send clocks have moved apart.
//! It changes when one side's clock pauses and the other's does not, typically
//! at the engine's ~120 s sync points and around pauses. One sequence step
//! ("slot") is one packet, i.e. `1000/54` ms.
//!
//! Up to 0.1.0 the second field was taken for the server's acknowledgement of our
//! uploads, and this number was called "input delay". It is not one: it equals
//! the server's own sequence (bytes 9,10) plus a constant in every packet checked,
//! so it carries nothing about when our inputs arrived. Whether drift is felt as
//! delay in the game is unknown. `echo.rs` measures how fast inputs come back.
//!
//! The difference has an arbitrary origin, so drift is measured against the
//! match's best level. That reference is the 99th percentile of the offset (not
//! the single maximum), which is robust to a brief kick-off spike yet still tracks
//! the baseline.
//!
//! These byte positions and masks are reverse-engineered and are not documented
//! by Konami; they can change with any game update. The tracker checks that the
//! decoded sequence advances at roughly the expected rate and disables itself if
//! it does not, so a wrong decode shows nothing rather than nonsense.

use crate::util::Micros;

/// One packet slot at the fixed send rate, in milliseconds.
pub const SLOT_MS: f64 = 1000.0 / 54.0;

const UP_SEQ_OFF: usize = 20;
const UP_SEQ_MASK: u16 = 0x0134;
const DN_SEQ_OFF: usize = 19;
const DN_SEQ_MASK: u16 = 0x2480;

/// Samples of each stream before validity is decided.
const WARMUP: u32 = 120;
/// Offsets kept for smoothing the current reading (~1 s at 54 pkt/s).
const SMOOTH: usize = 54;
/// Recompute the baseline percentile this often (downloads, ~1 s).
const REBASE: u32 = 54;
/// Baseline percentile of the offset (the least-delayed level, robustly).
const PCTL: f64 = 0.99;
/// Cap on stored samples; downsample beyond it (a very long session).
const ALL_CAP: usize = 120_000;
/// A decoded delay beyond this many slots (~11 s) is implausible: the decode is
/// wrong (or the game changed its format), so the tracker disables itself.
const MAX_PLAUSIBLE_SLOTS: i64 = 600;
/// Accepted client-sequence rate (packets/s) for the sanity check.
const RATE_MIN: f64 = 30.0;
const RATE_MAX: f64 = 80.0;
/// A delay move counts once it is at least this many ms away from the last
/// settled level (in either direction). Smaller wobble is treated as noise.
const JUMP_MS: i64 = 30;
/// After the delay stops advancing, wait this long with no further move before
/// reporting a change that never reversed (a rise that then holds). A reversal
/// of at least `JUMP_MS` reports at once, without waiting. Short enough that a
/// brief spike still surfaces, unlike the 2.5 s dwell it replaces.
const SETTLE_US: Micros = 500_000;

/// Coalesces a stream of delay readings into one event per *excursion*: a move
/// away from a settled level to a turning point. It reports the instant the move
/// reverses by `JUMP_MS`, or once the move has stopped advancing for `SETTLE_US`
/// (so a rise that holds is still reported). A continuous ramp therefore yields a
/// single event carrying its full size, not one per step — while brief spikes,
/// which the old fixed dwell swallowed, report as a rise and then its recovery.
/// Counting and peak tracking are deliberately kept out of here (they run per
/// packet, ungated) so this coalescing never hides a real excursion from them.
#[derive(Default)]
pub(crate) struct Excursion {
    anchor: Option<i64>,
    extreme: i64,
    dir: i8,
    quiet_ts: Micros,
}

impl Excursion {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feeds the current delay (ms) at time `ts`. Returns `Some((level, delta))`
    /// when an excursion completes: `level` is the turning point reached and
    /// `delta` the signed move from the previous settled level (positive = a rise,
    /// negative = a recovery); `|delta| >= JUMP_MS` always.
    pub(crate) fn update(&mut self, cur: i64, ts: Micros) -> Option<(i64, i64)> {
        let Some(anchor) = self.anchor else {
            self.anchor = Some(cur);
            self.quiet_ts = ts;
            return None;
        };
        if self.dir == 0 {
            let diff = cur - anchor;
            if diff.abs() >= JUMP_MS {
                self.dir = diff.signum() as i8;
                self.extreme = cur;
                self.quiet_ts = ts;
            }
            return None;
        }
        let d = self.dir as i64;
        if (cur - self.extreme) * d > 0 {
            // Still advancing in the same direction: extend the excursion.
            self.extreme = cur;
            self.quiet_ts = ts;
            return None;
        }
        let retreat = (self.extreme - cur) * d;
        let settled = ts - self.quiet_ts >= SETTLE_US;
        if retreat < JUMP_MS && !settled {
            return None;
        }
        let level = self.extreme;
        let delta = level - anchor;
        self.anchor = Some(level);
        if retreat >= JUMP_MS {
            // Reversed: open the opposite excursion straight away.
            let ndiff = cur - level;
            self.dir = if ndiff.abs() >= JUMP_MS {
                ndiff.signum() as i8
            } else {
                0
            };
            self.extreme = cur;
        } else {
            // Stalled in place: the move is done.
            self.dir = 0;
            self.extreme = level;
        }
        self.quiet_ts = ts;
        Some((level, delta))
    }
}

pub fn slots_to_ms(slots: i64) -> i64 {
    (slots as f64 * SLOT_MS).round() as i64
}

fn decode(payload: &[u8], off: usize, mask: u16) -> Option<u16> {
    let raw = u16::from_be_bytes([*payload.get(off)?, *payload.get(off + 1)?]);
    Some(0xFFFF - (raw ^ mask))
}

/// Unwraps a 16-bit counter that increases over time into a monotonic value.
#[derive(Default)]
struct Unwrap {
    base: i64,
    last: Option<u16>,
}

impl Unwrap {
    fn push(&mut self, v: u16) -> i64 {
        if let Some(p) = self.last {
            if v < p && p - v > 30000 {
                self.base += 65536;
            } else if v > p && v - p > 30000 {
                self.base -= 65536;
            }
        }
        self.last = Some(v);
        v as i64 + self.base
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Warmup,
    Valid,
    Disabled,
}

/// Tracks the clock drift for the current client-server match.
pub struct DelayTracker {
    state: State,
    up: Unwrap,
    dn: Unwrap,
    up_seq: Option<i64>,
    up_samples: u32,
    dn_samples: u32,
    up_first: Option<(i64, Micros)>,
    up_last: Option<(i64, Micros)>,
    recent: Vec<i64>,
    all: Vec<i64>,
    since_rebase: u32,
    baseline: Option<i64>,
    cur_slots: i64,
    peak_slots: i64,
    floor_slots: i64,
    period_peak: i64,
    period_floor: i64,
    sum_slots: i64,
    n_samples: u64,
    exc: Excursion,
    n_increases: u32,
    n_decreases: u32,
    // Each send clock's slip vs the fixed ~54 pkt/s rate since its first packet,
    // smoothed (ms). The difference of the two is the drift; shown side by side so
    // you can see which clock moved. up = your client, dn = the server.
    up_phase: Phase,
    dn_phase: Phase,
}

/// Tracks whether one side's packet clock is *moving* right now, as ms.
///
/// The raw quantity is cumulative slip from the nominal 54 pkt/s since the first
/// packet — but that only grows at stoppages and otherwise holds, so its absolute
/// value is a large, confusing constant mid-match (e.g. +2642 ms while nothing is
/// wrong). What is useful live is the *deviation* from each side's own recent
/// level: a fast EMA minus a slow one. In calm play both track together and this
/// reads ~0; when a clock pauses, the fast EMA jumps ahead of the slow and it
/// spikes, then settles back as the slow one catches up. So it answers "which
/// clock just moved", not "how much has banked since kickoff".
#[derive(Default)]
pub(crate) struct Phase {
    anchor: Option<(Micros, i64)>,
    fast: f64,
    slow: f64,
    have: bool,
}

impl Phase {
    // ~1 s and ~40 s time constants at 54 pkt/s.
    const FAST: f64 = 0.02;
    const SLOW: f64 = 0.0005;

    pub(crate) fn push(&mut self, ts: Micros, seq: i64) {
        match self.anchor {
            None => self.anchor = Some((ts, seq)),
            Some((t0, s0)) => {
                let slip = (ts - t0) as f64 / 1000.0 - (seq - s0) as f64 * SLOT_MS;
                if self.have {
                    self.fast += Self::FAST * (slip - self.fast);
                    self.slow += Self::SLOW * (slip - self.slow);
                } else {
                    self.fast = slip;
                    self.slow = slip;
                    self.have = true;
                }
            }
        }
    }
    /// Deviation of the fast level from the slow one (ms): how much this clock is
    /// moving right now. ~0 in steady play.
    pub(crate) fn ms(&self) -> Option<i64> {
        self.have.then(|| (self.fast - self.slow).round() as i64)
    }
    /// Drop the anchor so the next push starts fresh. Used after a real pause/resync,
    /// whose discontinuity would otherwise read as a huge false deviation.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

impl Default for DelayTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DelayTracker {
    pub fn new() -> Self {
        Self {
            state: State::Disabled,
            up: Unwrap::default(),
            dn: Unwrap::default(),
            up_seq: None,
            up_samples: 0,
            dn_samples: 0,
            up_first: None,
            up_last: None,
            recent: Vec::with_capacity(SMOOTH),
            all: Vec::new(),
            since_rebase: 0,
            baseline: None,
            cur_slots: 0,
            peak_slots: 0,
            floor_slots: i64::MAX,
            period_peak: 0,
            period_floor: i64::MAX,
            sum_slots: 0,
            n_samples: 0,
            exc: Excursion::new(),
            n_increases: 0,
            n_decreases: 0,
            up_phase: Phase::default(),
            dn_phase: Phase::default(),
        }
    }

    /// Average clock drift over the match, in ms (0 if none measured yet).
    pub fn avg_ms(&self) -> i64 {
        if self.n_samples == 0 {
            0
        } else {
            (self.sum_slots as f64 / self.n_samples as f64 * SLOT_MS).round() as i64
        }
    }
    /// How many sustained delay increases / recoveries were reported this match.
    pub fn increases(&self) -> u32 {
        self.n_increases
    }
    pub fn decreases(&self) -> u32 {
        self.n_decreases
    }
    /// How much your client's send clock is moving right now, in ms (fast-vs-slow
    /// deviation; ~0 in steady play, spikes when your clock pauses). `None` before
    /// it is measured. The server's is `server_slip_ms`.
    pub fn client_slip_ms(&self) -> Option<i64> {
        (self.state == State::Valid)
            .then(|| self.up_phase.ms())
            .flatten()
    }
    /// The server's send-clock slip in ms (see `client_slip_ms`).
    pub fn server_slip_ms(&self) -> Option<i64> {
        (self.state == State::Valid)
            .then(|| self.dn_phase.ms())
            .flatten()
    }

    /// Returns `Some((level_ms, signed_delta_ms))` when a delay excursion completes
    /// (positive delta = a rise, negative = a recovery), coalescing a continuous
    /// move into one event via [`Excursion`]. Each completed excursion is counted
    /// as one increase or decrease, so the summary counts match the live events.
    pub fn check_jump(&mut self, ts: Micros) -> Option<(i64, i64)> {
        if self.state != State::Valid {
            return None;
        }
        let cur = self.cur_ms();
        let (level, delta) = self.exc.update(cur, ts)?;
        if delta > 0 {
            self.n_increases += 1;
        } else {
            self.n_decreases += 1;
        }
        Some((level, delta))
    }

    /// Starts tracking for a new match. Only client-server matches are measured;
    /// peer-to-peer uses a different wire format (see `ef_p2p_inspect`).
    pub fn reset(&mut self, p2p: bool) {
        *self = Self::new();
        if !p2p {
            self.state = State::Warmup;
        }
    }

    pub fn valid(&self) -> bool {
        self.state == State::Valid
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn cur_slots(&self) -> i64 {
        self.cur_slots
    }
    pub fn cur_ms(&self) -> i64 {
        slots_to_ms(self.cur_slots)
    }
    pub fn peak_slots(&self) -> i64 {
        self.peak_slots
    }
    /// The lowest clock drift seen this match, in ms.
    pub fn floor_ms(&self) -> i64 {
        if self.floor_slots == i64::MAX {
            0
        } else {
            slots_to_ms(self.floor_slots)
        }
    }
    pub fn peak_ms(&self) -> i64 {
        slots_to_ms(self.peak_slots)
    }

    /// A local -> server game packet: update the client sequence.
    pub fn on_upload(&mut self, payload: &[u8], ts: Micros) {
        if self.state == State::Disabled {
            return;
        }
        let Some(raw) = decode(payload, UP_SEQ_OFF, UP_SEQ_MASK) else {
            return;
        };
        let seq = self.up.push(raw);
        self.up_phase.push(ts, seq);
        self.up_seq = Some(seq);
        self.up_samples += 1;
        if self.up_first.is_none() {
            self.up_first = Some((seq, ts));
        }
        self.up_last = Some((seq, ts));
    }

    /// A server -> local game packet: update the server's clock and the offset.
    pub fn on_download(&mut self, payload: &[u8], ts: Micros) {
        if self.state == State::Disabled {
            return;
        }
        let Some(raw) = decode(payload, DN_SEQ_OFF, DN_SEQ_MASK) else {
            return;
        };
        let srv = self.dn.push(raw);
        self.dn_phase.push(ts, srv);
        self.dn_samples += 1;
        let Some(up) = self.up_seq else { return };

        // Smooth the raw offset; more negative = the server's clock is further
        // behind ours.
        self.recent.push(srv - up);
        if self.recent.len() > SMOOTH {
            self.recent.remove(0);
        }
        let mut sorted = self.recent.clone();
        sorted.sort_unstable();
        let smoothed = sorted[sorted.len() / 2];

        if self.state == State::Warmup && self.up_samples >= WARMUP && self.dn_samples >= WARMUP {
            self.state = if self.rate_ok() {
                State::Valid
            } else {
                State::Disabled
            };
        }
        if self.state != State::Valid {
            return;
        }

        // Keep the post-warmup offsets and periodically recompute the baseline
        // as their high percentile (the clean, least-delayed level).
        self.all.push(smoothed);
        if self.all.len() > ALL_CAP {
            self.all = self.all.iter().step_by(2).copied().collect();
        }
        self.since_rebase += 1;
        if self.baseline.is_none() || self.since_rebase >= REBASE {
            self.rebase();
            self.since_rebase = 0;
        }

        let base = self.baseline.unwrap_or(smoothed);
        self.cur_slots = (base - smoothed).max(0);
        if self.cur_slots > MAX_PLAUSIBLE_SLOTS {
            self.state = State::Disabled; // decode is wrong, not an 11 s delay
            self.cur_slots = 0;
            return;
        }
        self.peak_slots = self.peak_slots.max(self.cur_slots);
        self.floor_slots = self.floor_slots.min(self.cur_slots);
        self.period_peak = self.period_peak.max(self.cur_slots);
        self.period_floor = self.period_floor.min(self.cur_slots);
        self.sum_slots += self.cur_slots;
        self.n_samples += 1;
    }

    /// The (floor, peak) delay in ms over the current recap period, then resets
    /// both for the next period. The floor is the lowest level this minute (a
    /// floor that keeps climbing is drift that is not being recovered); the peak is
    /// the worst, surfacing brief spikes the sustained-change events filter out.
    pub fn take_period_range_ms(&mut self) -> (i64, i64) {
        let floor = if self.period_floor == i64::MAX {
            0
        } else {
            slots_to_ms(self.period_floor)
        };
        let peak = slots_to_ms(self.period_peak);
        self.period_peak = self.cur_slots;
        self.period_floor = self.cur_slots;
        (floor, peak)
    }

    fn rebase(&mut self) {
        if self.all.is_empty() {
            return;
        }
        let mut v = self.all.clone();
        let k = (((v.len() as f64) * PCTL) as usize).min(v.len() - 1);
        v.select_nth_unstable(k);
        self.baseline = Some(v[k]);
    }

    /// The client sequence must advance at roughly the fixed send rate; if it
    /// does not, the field positions or masks are wrong for this traffic.
    fn rate_ok(&self) -> bool {
        let (Some((s0, t0)), Some((s1, t1))) = (self.up_first, self.up_last) else {
            return false;
        };
        let secs = (t1 - t0) as f64 / 1_000_000.0;
        let adv = (s1 - s0) as f64;
        if secs < 1.0 || adv <= 0.0 {
            return false;
        }
        let rate = adv / secs;
        (RATE_MIN..=RATE_MAX).contains(&rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a client-server payload with the given masked counter set.
    fn payload(off: usize, mask: u16, value: u16) -> Vec<u8> {
        let mut v = vec![0u8; 64];
        let raw = (0xFFFF - value) ^ mask;
        v[off..off + 2].copy_from_slice(&raw.to_be_bytes());
        v
    }
    fn up(seq: u16) -> Vec<u8> {
        payload(UP_SEQ_OFF, UP_SEQ_MASK, seq)
    }
    fn dn(ack: u16) -> Vec<u8> {
        payload(DN_SEQ_OFF, DN_SEQ_MASK, ack)
    }

    #[test]
    fn decode_roundtrip() {
        assert_eq!(decode(&up(1000), UP_SEQ_OFF, UP_SEQ_MASK), Some(1000));
    }

    #[test]
    fn p2p_match_is_not_tracked() {
        let mut d = DelayTracker::new();
        d.reset(true);
        assert!(!d.valid());
    }

    #[test]
    fn accumulates_when_ack_falls_behind() {
        let mut d = DelayTracker::new();
        d.reset(false);
        // Warm up in lockstep: ack trails the sequence by a constant 1000, so the
        // offset is flat and the delay stays zero.
        let mut ts = 0i64;
        let base = 10_000u16;
        for k in 0..300u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            d.on_download(&dn(base + k - 1000), ts);
        }
        assert!(d.valid(), "tracker should validate at the correct rate");
        assert_eq!(d.cur_slots(), 0);

        // The server's ack now freezes while we keep sending 40 more packets;
        // then it stays frozen. The offset settles 40 slots below the clean
        // baseline => 40 slots of drift.
        let last_seq = base + 299;
        let frozen_ack = last_seq - 1000;
        for k in 1..=40u16 {
            ts += 18_518;
            d.on_upload(&up(last_seq + k), ts);
            d.on_download(&dn(frozen_ack), ts);
        }
        for _ in 0..SMOOTH * 2 {
            ts += 18_518;
            d.on_download(&dn(frozen_ack), ts);
        }
        assert_eq!(
            d.cur_slots(),
            40,
            "40-packet ack stall => 40 slots of delay"
        );
        assert_eq!(d.cur_ms(), slots_to_ms(40));
        assert!(d.peak_slots() >= 40);
    }

    #[test]
    fn excursion_ramp_coalesces_to_one_event() {
        // A continuous climb to a plateau must yield ONE event carrying the full
        // size (not one per step), reported once the delay settles.
        let mut e = Excursion::new();
        let mut ts = 0i64;
        assert_eq!(e.update(0, ts), None, "first reading just anchors");
        for step in (30..=200).step_by(10) {
            ts += 18_518;
            assert_eq!(e.update(step, ts), None, "still climbing: no event yet");
        }
        // Delay holds at 200; after SETTLE_US a single rise event fires.
        ts += SETTLE_US;
        assert_eq!(
            e.update(200, ts),
            Some((200, 200)),
            "one coalesced rise of the full 200 ms"
        );
        ts += SETTLE_US;
        assert_eq!(e.update(200, ts), None, "holding: no repeat");
    }

    #[test]
    fn excursion_brief_spike_reports_rise_then_recovery() {
        // Regression guard for the beta.7 dwell: a spike far shorter than the old
        // 2.5 s dwell must still report — as a rise, then its recovery — rather
        // than being swallowed.
        let mut e = Excursion::new();
        let mut ts = 0i64;
        assert_eq!(e.update(0, ts), None);
        ts += 18_518;
        assert_eq!(e.update(150, ts), None, "spike opens an excursion");
        // One packet later it has already turned back down.
        ts += 18_518;
        assert_eq!(
            e.update(0, ts),
            Some((150, 150)),
            "the spike reports its peak as a rise on reversal"
        );
        // The return to baseline reports as a recovery once it settles.
        ts += SETTLE_US;
        assert_eq!(
            e.update(0, ts),
            Some((0, -150)),
            "the return reports as a recovery"
        );
    }

    #[test]
    fn excursion_ignores_subthreshold_wobble() {
        let mut e = Excursion::new();
        let mut ts = 0i64;
        assert_eq!(e.update(0, ts), None);
        for v in [10, 20, 29, 15, 0, 25] {
            ts += 18_518 + SETTLE_US; // even with long gaps, wobble under JUMP_MS is silent
            assert_eq!(e.update(v, ts), None, "{v} ms is within noise");
        }
    }

    #[test]
    fn spike_is_detected_counted_and_peaked_end_to_end() {
        // Drive the whole tracker through a brief spike the way the monitor does
        // (check_jump once per download packet). The spike must be counted and
        // captured by the peak, proving the dwell no longer hides it.
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        let base = 10_000u16;
        let pump = |d: &mut DelayTracker, ack: u16, ts: i64| {
            d.on_download(&dn(ack), ts);
            d.check_jump(ts)
        };
        for k in 0..300u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            pump(&mut d, base + k - 1000, ts);
        }
        // Spike: freeze the ack for a short burst to build delay, per packet.
        let last = base + 299;
        for k in 1..=40u16 {
            ts += 18_518;
            d.on_upload(&up(last + k), ts);
            pump(&mut d, last - 1000, ts);
        }
        for _ in 0..SMOOTH * 2 {
            ts += 18_518;
            pump(&mut d, last - 1000, ts);
        }
        assert!(d.peak_ms() > JUMP_MS, "peak captured the spike");
        // Return to lockstep -> delay ~0, then let it settle.
        for k in 41..=160u16 {
            ts += 18_518;
            d.on_upload(&up(last + k), ts);
            pump(&mut d, last + k - 1000, ts);
        }
        ts += SETTLE_US;
        pump(&mut d, last + 160 - 1000, ts);
        assert!(d.increases() >= 1, "the rise was counted");
        assert!(d.decreases() >= 1, "the recovery was counted");
    }

    #[test]
    fn wrong_rate_disables() {
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        for k in 0..300u16 {
            ts += 18_518;
            d.on_upload(&up(10_000 + k / 100), ts); // barely advances
            d.on_download(&dn(9_000), ts);
        }
        assert!(!d.valid(), "implausible rate must disable the tracker");
    }

    #[test]
    fn handles_16bit_wraparound() {
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        // Start near the top so both counters wrap past 65535 mid-match.
        for k in 0..400u32 {
            ts += 18_518;
            let seq = (65_300 + k) as u16;
            let ack = (65_300 + k).wrapping_sub(1000) as u16;
            d.on_upload(&up(seq), ts);
            d.on_download(&dn(ack), ts);
        }
        assert!(d.valid());
        assert_eq!(
            d.cur_slots(),
            0,
            "wraparound must not create spurious delay"
        );
    }

    #[test]
    fn short_payload_is_ignored() {
        let mut d = DelayTracker::new();
        d.reset(false);
        d.on_upload(&[0u8; 10], 1000); // too short for bytes 20..22
        d.on_download(&[0u8; 10], 1000); // too short for bytes 19..21
        assert!(!d.valid(), "no decodable samples => never validates");
        assert_eq!(d.cur_slots(), 0);
    }

    #[test]
    fn brief_low_delay_spike_does_not_inflate_baseline() {
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        let base = 10_000u16;
        // 99.5% of the match sits at a 1030-step lead; 0.5% briefly improves to
        // 1000. A max baseline would latch on the spike and report ~30 slots for
        // the bulk; the percentile baseline must ignore it.
        for k in 0..600u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            let lead = if k % 200 == 199 { 1000 } else { 1030 };
            d.on_download(&dn(base + k - lead), ts);
        }
        for k in 600..660u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            d.on_download(&dn(base + k - 1030), ts);
        }
        assert!(
            d.cur_slots() <= 2,
            "a rare low-delay spike must not inflate the baseline (got {})",
            d.cur_slots()
        );
    }
}
