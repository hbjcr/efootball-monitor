//! Experimental: one-sided input-delay accumulation in a client-server match.
//!
//! eFootball client-server game packets carry obfuscated 16-bit counters behind
//! static XOR masks. The values count *down*, so the real number is
//! `0xFFFF - (raw ^ mask)`:
//!
//! | field                           | direction        | bytes | mask     |
//! |---------------------------------|------------------|-------|----------|
//! | client sequence                 | local  -> server | 20,21 | `0x0134` |
//! | server's ack of the client seq  | server -> local  | 19,20 | `0x2480` |
//!
//! The server's acknowledgement of our uploads falls behind our latest sent
//! sequence whenever the engine pauses at a ~120 s sync point to wait for a late
//! participant: the on-time client keeps that timing lead and never gives it back
//! during play, which is felt as input delay. One sequence step ("slot") is one
//! packet at the fixed ~54 pkt/s send rate, i.e. `1000/54` ms.
//!
//! The offset `server_ack - client_seq` has an arbitrary origin, so the delay is
//! measured against the match's least-delayed level. That reference is the 99th
//! percentile of the offset (not the single maximum), which is robust to a brief
//! kick-off spike yet still tracks the clean baseline.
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
const DN_ACK_OFF: usize = 19;
const DN_ACK_MASK: u16 = 0x2480;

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
/// Report a delay change once it differs from the last reported level by at least
/// this many ms (in either direction).
const JUMP_MS: i64 = 30;
/// The change must persist at least this long before it is reported, so fast sync
/// transients (the delay sweeping up and back within ~1-2 s) are filtered out and
/// only sustained changes surface.
const JUMP_DWELL_US: Micros = 2_500_000;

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

/// Tracks the input-delay accumulation for the current client-server match.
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
    period_peak: i64,
    sum_slots: i64,
    n_samples: u64,
    reported_ms: Option<i64>,
    pend_since: Option<Micros>,
    n_increases: u32,
    n_decreases: u32,
    peak_sustained_ms: i64,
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
            period_peak: 0,
            sum_slots: 0,
            n_samples: 0,
            reported_ms: None,
            pend_since: None,
            n_increases: 0,
            n_decreases: 0,
            peak_sustained_ms: 0,
        }
    }

    /// Highest *sustained* input delay reported this match, in ms. Unlike
    /// [`peak_ms`](Self::peak_ms) this ignores brief sync transients, because it
    /// only counts levels that passed the jump dwell.
    pub fn peak_sustained_ms(&self) -> i64 {
        self.peak_sustained_ms
    }

    /// Average input delay over the match, in ms (0 if none measured yet).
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

    /// Returns `Some((current_ms, signed_delta_ms))` when the input delay has
    /// held at least `JUMP_MS` away from the last reported level for at least
    /// `JUMP_DWELL_US` (positive delta = increased, negative = recovered). The
    /// dwell filters fast sync transients; a brief spike that reverts is ignored.
    pub fn check_jump(&mut self, ts: Micros) -> Option<(i64, i64)> {
        if self.state != State::Valid {
            return None;
        }
        let cur = self.cur_ms();
        let Some(level) = self.reported_ms else {
            self.reported_ms = Some(cur);
            return None;
        };
        if (cur - level).abs() < JUMP_MS {
            self.pend_since = None;
            return None;
        }
        match self.pend_since {
            None => {
                self.pend_since = Some(ts);
                None
            }
            Some(t0) if ts - t0 >= JUMP_DWELL_US => {
                self.reported_ms = Some(cur);
                self.pend_since = None;
                let delta = cur - level;
                if delta > 0 {
                    self.n_increases += 1;
                } else {
                    self.n_decreases += 1;
                }
                self.peak_sustained_ms = self.peak_sustained_ms.max(cur);
                Some((cur, delta))
            }
            _ => None,
        }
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
        self.up_seq = Some(seq);
        self.up_samples += 1;
        if self.up_first.is_none() {
            self.up_first = Some((seq, ts));
        }
        self.up_last = Some((seq, ts));
    }

    /// A server -> local game packet: update the server's ack and the offset.
    pub fn on_download(&mut self, payload: &[u8]) {
        if self.state == State::Disabled {
            return;
        }
        let Some(raw) = decode(payload, DN_ACK_OFF, DN_ACK_MASK) else {
            return;
        };
        let ack = self.dn.push(raw);
        self.dn_samples += 1;
        let Some(up) = self.up_seq else { return };

        // Smooth the raw offset; more negative = the server is further behind
        // acknowledging our uploads = more input delay on our side.
        self.recent.push(ack - up);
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
        self.period_peak = self.period_peak.max(self.cur_slots);
        self.sum_slots += self.cur_slots;
        self.n_samples += 1;
    }

    /// Worst delay in the current recap period (ms), then resets for the next
    /// period. Surfaces brief spikes that the sustained-change events filter out.
    pub fn take_period_peak_ms(&mut self) -> i64 {
        let p = self.period_peak;
        self.period_peak = self.cur_slots;
        slots_to_ms(p)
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
        payload(DN_ACK_OFF, DN_ACK_MASK, ack)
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
            d.on_download(&dn(base + k - 1000));
        }
        assert!(d.valid(), "tracker should validate at the correct rate");
        assert_eq!(d.cur_slots(), 0);

        // The server's ack now freezes while we keep sending 40 more packets;
        // then it stays frozen. The offset settles 40 slots below the clean
        // baseline => 40 slots of added input delay.
        let last_seq = base + 299;
        let frozen_ack = last_seq - 1000;
        for k in 1..=40u16 {
            ts += 18_518;
            d.on_upload(&up(last_seq + k), ts);
            d.on_download(&dn(frozen_ack));
        }
        for _ in 0..SMOOTH * 2 {
            d.on_download(&dn(frozen_ack));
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
    fn jump_fires_after_dwell_then_silent() {
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        let base = 10_000u16;
        for k in 0..300u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            d.on_download(&dn(base + k - 1000));
        }
        assert_eq!(d.check_jump(ts), None, "flat baseline anchors at 0");
        // Build ~40 slots of delay by freezing the ack.
        let last = base + 299;
        let frozen = last - 1000;
        for k in 1..=40u16 {
            ts += 18_518;
            d.on_upload(&up(last + k), ts);
            d.on_download(&dn(frozen));
        }
        for _ in 0..SMOOTH * 2 {
            d.on_download(&dn(frozen));
        }
        // The delay is now elevated, but a jump only fires after it has persisted.
        assert_eq!(d.check_jump(ts), None, "elevated but dwell not met yet");
        assert!(
            d.check_jump(ts + JUMP_DWELL_US).is_some(),
            "sustained past the dwell: a jump fires"
        );
        assert_eq!(
            d.check_jump(ts + JUMP_DWELL_US + 1),
            None,
            "same level: no repeat"
        );
    }

    #[test]
    fn transient_shorter_than_dwell_is_ignored() {
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        let base = 10_000u16;
        for k in 0..300u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            d.on_download(&dn(base + k - 1000));
        }
        assert_eq!(d.check_jump(ts), None);
        // Spike the delay briefly...
        let last = base + 299;
        for k in 1..=40u16 {
            ts += 18_518;
            d.on_upload(&up(last + k), ts);
            d.on_download(&dn(last - 1000));
        }
        for _ in 0..SMOOTH * 2 {
            d.on_download(&dn(last - 1000));
        }
        assert_eq!(d.check_jump(ts), None, "spike starts pending");
        // ...then it reverts well before the dwell elapses.
        for k in 41..=120u16 {
            ts += 18_518;
            d.on_upload(&up(last + k), ts);
            d.on_download(&dn(last + k - 1000)); // back in lockstep -> delay ~0
        }
        for _ in 0..SMOOTH * 2 {
            d.on_download(&dn(last + 120 - 1000));
        }
        assert_eq!(
            d.check_jump(ts + 1_000_000),
            None,
            "reverted before the dwell: no jump"
        );
    }

    #[test]
    fn wrong_rate_disables() {
        let mut d = DelayTracker::new();
        d.reset(false);
        let mut ts = 0i64;
        for k in 0..300u16 {
            ts += 18_518;
            d.on_upload(&up(10_000 + k / 100), ts); // barely advances
            d.on_download(&dn(9_000));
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
            d.on_download(&dn(ack));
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
        d.on_download(&[0u8; 10]); // too short for bytes 19..21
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
            d.on_download(&dn(base + k - lead));
        }
        for k in 600..660u16 {
            ts += 18_518;
            d.on_upload(&up(base + k), ts);
            d.on_download(&dn(base + k - 1030));
        }
        assert!(
            d.cur_slots() <= 2,
            "a rare low-delay spike must not inflate the baseline (got {})",
            d.cur_slots()
        );
    }
}
