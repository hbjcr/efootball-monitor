//! Experimental: input delay and stream manipulation for a peer-to-peer match.
//!
//! Peer-to-peer game packets (`0x0000`) are not relayed through a server, so the
//! client-server input-delay metric (see [`crate::delay`]) does not apply. P2P
//! has its own, more direct signals, decoded from the plaintext parts of the
//! stream (verified in the project's captures / `ef_p2p_inspect.py`):
//!
//! | field | bytes | meaning |
//! |---|---|---|
//! | sequence | 2–3 | +1 per packet, ~54 pkt/s |
//! | flags | 4 | `0x80` = timing probe, `0x40` = probe reply |
//! | starvation | 5 | 100 ms units since the sender last got a peer frame |
//! | echoed seq | 7–8 | (reply) the probed sequence being answered |
//! | hold ms | 9–10 | (reply) how long the responder held before replying |
//!
//! Input delay = our probe's round-trip minus the opponent's reported hold, i.e.
//! our end-to-end input-confirmation time to the opponent. Manipulation shows as
//! one-sided loss or hold-then-burst on the opponent's inbound stream while the
//! round-trip stays flat ("hard drop, path up"), plus starvation episodes.
//!
//! These offsets are reverse-engineered and undocumented by Konami.

use crate::delay::Phase;
use crate::overlay::Flash;
use crate::util::Micros;
use std::collections::{HashMap, HashSet};

const SMOOTH: usize = 12; // probes arrive ~every 5 s; smooth a few
const STALL_MS: i64 = 70; // inbound arrival gap counted as a hold/stall
const BUNCH_MS: i64 = 9; // a gap this short right after a stall = catch-up burst
const SPIKE_MS: i64 = 150; // probe RTT at/above this (and ≫ baseline) = a spike
const NOMINAL_MS: i64 = 18; // one frame interval (~1000/54); excess over this is lag
const SLOT_MS: f64 = 1000.0 / 54.0; // nominal frame interval for the seq-vs-clock slip
const SLIP_MS: f64 = 40.0; // per-packet seq-vs-clock jump (hold/release) counted as a slip
const PAUSE_MS: i64 = 250; // an inbound gap this large is a pause/resync: re-anchor the phase
const MAX_OUTSTANDING: usize = 256;
const RATE_LOW: u32 = 35; // inbound packets/s below this (and >0) = throttled throughput
const RATE_NOMINAL: u32 = 53; // packets/s below this (but >= RATE_LOW) = mild frame-rate throttle
const THROTTLE_MIN_S: u32 = 20; // seconds of mild throttle before it is called out as a signature
const WARMUP_BUCKETS: u32 = 3; // skip the first few seconds (stream ramp-up)
const BUCKET_UNSET: i64 = i64::MIN;

fn u16be(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}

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

/// A per-minute summary, returned by [`P2pDelay::take_period`].
pub struct P2pSummary {
    pub floor_ms: Option<i64>,
    pub peak_ms: Option<i64>,
    pub loss_pct: f32,
    pub holds: u32,
    pub dups: u32,
    pub starvations: u32,
    /// Average opponent-packet payload size this period, bytes. Larger payloads
    /// pack more redundant/catch-up frames; observational, not a verdict.
    pub in_paylen_avg: u32,
    /// High one-sided loss while the round-trip stayed flat (lag-switch-like).
    pub drop_with_flat_rtt: bool,
}

/// Match-wide signals used to name the opponent's most likely methods.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct P2pReport {
    pub holds: u32,
    pub starvations: u32,
    pub spikes: u32,
    pub bunches: u32,
    pub dups: u32,
    pub reorder: u32,
    pub collapse_s: u32,
    pub min_rate: u32,
    pub throttle_s: u32,
    pub throttle_avg: u32,
    pub cum_stall_ms: i64,
    pub peak_ms: i64,
    pub baseline_ms: i64,
    pub worst_loss: f32,
    pub lag_switch: bool,
    pub have_delay: bool,
}

/// Name the opponent's most likely manipulation methods from a match report.
///
/// Returns one short line of evidence per finding, worst first. An empty vec
/// means nothing in the packet stream looked manipulated (which does not rule
/// out receive-side or engine cheats — those leave no network signature).
/// One named network-manipulation signature observed on the stream. `kind` is a
/// stable tag (so the live view can announce each one once); `msg` is the
/// observational description shown live and in the summary.
pub type Signature = (&'static str, String);

pub fn likely_cheats(r: &P2pReport, duration_s: i64) -> Vec<Signature> {
    let mut v: Vec<Signature> = Vec::new();
    let mins = (duration_s.max(60) as f32) / 60.0;
    // Repeated inbound stalls / accumulated lag: hold-and-release throttling.
    if r.holds as f32 / mins >= 2.0 || r.cum_stall_ms >= 3000 {
        let loss = if r.worst_loss < 1.0 {
            "loss near zero".to_string()
        } else {
            format!("loss up to {:.1}%", r.worst_loss)
        };
        v.push((
            "throttling",
            format!(
                "Stream throttling (hold-and-release) - {} inbound stalls, ~{:.1}s of accumulated lag, {loss}",
                r.holds,
                r.cum_stall_ms as f32 / 1000.0,
            ),
        ));
    }
    // Sustained low throughput (not bursty stalls): a bandwidth cap.
    if r.collapse_s >= 5 {
        v.push((
            "bandwidth_cap",
            format!(
                "Bandwidth cap (sustained throughput collapse) - inbound rate held near {}/s (normal ~54/s) for {}s",
                r.min_rate, r.collapse_s,
            ),
        ));
    }
    // Mild, sustained send-rate reduction (below 54/s but not a collapse) with loss
    // near zero: frame-rate modulation (the "send fewer" mechanism). The opponent sends
    // 50-53 of the 54 frames per window; the missing frames are never sent (not delayed,
    // not dropped), so the sequence stays contiguous and the deficit accrues one-sided
    // into the clock gap until a resync clears it. Nothing is anomalous to block
    // packet-by-packet - this is what survives a SLIP/hold-and-release filter.
    if r.throttle_s >= THROTTLE_MIN_S && r.worst_loss < 1.0 {
        v.push((
            "rate_modulation",
            format!(
                "Frame-rate modulation - opponent's send rate held near {}/s (normal 54/s) for {}s, loss near zero (fewer frames sent, not delayed - no catch-up burst)",
                r.throttle_avg, r.throttle_s,
            ),
        ));
    }
    // Round-trip spikes far above the match's clean baseline: latency injection.
    if r.spikes >= 2 || (r.peak_ms >= SPIKE_MS && r.peak_ms >= r.baseline_ms.max(1) * 3) {
        v.push((
            "latency_spikes",
            format!(
                "Injected latency spikes - input delay peaked at {} ms (baseline ~{} ms)",
                r.peak_ms, r.baseline_ms,
            ),
        ));
    }
    // Our client repeatedly reports it is not receiving their frames.
    if r.starvations as f32 / mins >= 1.0 || r.starvations >= 10 {
        v.push((
            "starvation",
            format!(
                "Frame starvation - your client reported not receiving their frames {} times (they withhold their outbound stream)",
                r.starvations,
            ),
        ));
    }
    // One-sided loss with a flat round-trip: lag switch / deliberate drops.
    if r.lag_switch {
        v.push((
            "lag_switch",
            "Lag switch - bursts of one-sided packet loss while the round-trip stayed flat (deliberate drops)"
                .to_string(),
        ));
    }
    // Duplicate sequence numbers: the game never reuses a seq, so any is injected.
    if r.dups as f32 / mins >= 2.0 || r.dups >= 20 {
        v.push((
            "duplication",
            format!(
                "Packet duplication - {} duplicate frames (the game never reuses a sequence number, so these are injected)",
                r.dups,
            ),
        ));
    }
    // Out-of-order arrivals beyond the ~none a healthy stream produces.
    if r.reorder as f32 / mins >= 2.0 || r.reorder >= 20 {
        v.push((
            "reordering",
            format!(
                "Packet reordering - {} out-of-order arrivals (deliberate reordering of the stream)",
                r.reorder,
            ),
        ));
    }
    v
}

pub struct P2pDelay {
    enabled: bool,
    out_probes: HashMap<u16, Micros>,
    recent_rtt: Vec<i64>,
    cur_delay_ms: i64,
    // Match-wide probe round-trip peak, kept for the spike signature only (input
    // delay / its peak are the clock gap now, see refresh_delay).
    rtt_peak: i64,
    // Per-packet seq-vs-clock slip detection (hold/release gap-steering).
    slip_prev: Option<(Micros, i64)>,
    slip_pending: bool,
    m_slip: u32,
    // Last outbound game-packet time, to re-anchor our own phase after a send pause.
    out_prev_ts: Option<Micros>,
    have_delay: bool,
    exc: crate::delay::Excursion,
    sum_ms: i64,
    n_delay_samples: u64,
    n_increases: u32,
    n_decreases: u32,
    peak_ms: i64,
    // match-wide totals (reset only at match start, in reset())
    m_holds: u32,
    m_starv: u32,
    m_spikes: u32,
    m_bunch: u32,
    m_dups: u32,
    m_reorder: u32,
    cum_stall_ms: i64,
    m_worst_loss: f32,
    m_lag_switch: bool,
    m_baseline: i64,
    // opponent payload size (observational frame-packing proxy)
    m_paylen_sum: u64,
    m_paylen_n: u32,
    cur_paylen: f32,
    // most recent disruption (hold/starve/spike), for forced-disconnect detection
    last_event: Option<Micros>,
    // inbound throughput, counted in 1-second wall-clock buckets
    cur_bucket: i64,
    cur_bucket_count: u32,
    buckets_seen: u32,
    m_collapse_s: u32,
    m_min_rate: u32,
    m_throttle_s: u32,
    m_throttle_sum: u32,
    // per-period accumulators
    in_unwrap: Unwrap,
    out_unwrap: Unwrap,
    // Send-clock phase for each side (same gauge as client-server; see crate::delay).
    // `you` from our own outbound seq vs wall clock (clean); `opp` from their inbound
    // seq vs arrival (EMA-smoothed, so holds show as transient spikes). Reads ~0 in
    // steady play, rises when that client's schedule falls behind.
    you_phase: Phase,
    opp_phase: Phase,
    last_in_ts: Option<Micros>,
    p_first: Option<i64>,
    p_max: Option<i64>,
    p_seen: HashSet<i64>,
    p_dups: u32,
    p_holds: u32,
    p_starv: u32,
    p_paylen_sum: u64,
    p_paylen_n: u32,
    in_starv: bool,
    p_rtts: Vec<i64>,
    p_peak: i64,
    just_held: bool,
}

impl Default for P2pDelay {
    fn default() -> Self {
        Self::new()
    }
}

impl P2pDelay {
    pub fn new() -> Self {
        Self {
            enabled: false,
            out_probes: HashMap::new(),
            recent_rtt: Vec::new(),
            cur_delay_ms: 0,
            rtt_peak: 0,
            slip_prev: None,
            slip_pending: false,
            m_slip: 0,
            out_prev_ts: None,
            have_delay: false,
            exc: crate::delay::Excursion::new(),
            sum_ms: 0,
            n_delay_samples: 0,
            n_increases: 0,
            n_decreases: 0,
            peak_ms: 0,
            m_holds: 0,
            m_starv: 0,
            m_spikes: 0,
            m_bunch: 0,
            m_dups: 0,
            m_reorder: 0,
            cum_stall_ms: 0,
            m_worst_loss: 0.0,
            m_lag_switch: false,
            m_baseline: i64::MAX,
            m_paylen_sum: 0,
            m_paylen_n: 0,
            cur_paylen: 0.0,
            last_event: None,
            cur_bucket: BUCKET_UNSET,
            cur_bucket_count: 0,
            buckets_seen: 0,
            m_collapse_s: 0,
            m_min_rate: u32::MAX,
            m_throttle_s: 0,
            m_throttle_sum: 0,
            in_unwrap: Unwrap::default(),
            out_unwrap: Unwrap::default(),
            you_phase: Phase::default(),
            opp_phase: Phase::default(),
            last_in_ts: None,
            p_first: None,
            p_max: None,
            p_seen: HashSet::new(),
            p_dups: 0,
            p_holds: 0,
            p_starv: 0,
            p_paylen_sum: 0,
            p_paylen_n: 0,
            in_starv: false,
            p_rtts: Vec::new(),
            p_peak: 0,
            just_held: false,
        }
    }

    /// Start tracking for a new match. Only peer-to-peer matches are measured.
    pub fn reset(&mut self, p2p: bool) {
        *self = Self::new();
        self.enabled = p2p;
    }

    pub fn have_delay(&self) -> bool {
        self.have_delay
    }
    pub fn cur_delay_ms(&self) -> i64 {
        self.cur_delay_ms
    }

    /// True once (then cleared) when the most recent inbound packet was a SLIP: its
    /// sequence stalled or jumped relative to the clock beyond normal jitter.
    pub fn took_slip(&mut self) -> bool {
        std::mem::take(&mut self.slip_pending)
    }

    /// Count of SLIP packets this match (seq-vs-clock jumps), for the summary.
    pub fn slip_count(&self) -> u32 {
        self.m_slip
    }

    /// Input delay = the induced clock gap (our send clock − opponent's): how far the
    /// manipulation has pushed us relative to them. This is what the player feels and
    /// what the overlay's `input delay` shows, and it feeds the delay-change detector,
    /// so a gap-steering cheat registers as input delay even when the round-trip is
    /// flat. The probe round-trip is kept only for the spike / flat-line signatures.
    /// `None` until both send clocks have settled.
    fn refresh_delay(&mut self) {
        // Input delay = the opponent's send-clock deviation: how far their game-state
        // stream has been pushed off schedule (their seq vs our arrival clock). That is
        // the induced delay the manipulation creates and the player feels. Our own send
        // clock (you_phase) is deliberately NOT used here: it carries our local send
        // stutter (menus/pauses) that spikes to several seconds and is not the opponent's
        // manipulation. you_phase stays for the clocks line and diagnostics.
        if let Some(o) = self.opp_phase.ms() {
            self.cur_delay_ms = o;
            self.have_delay = true;
            if self.cur_delay_ms.abs() <= 2000 {
                self.peak_ms = self.peak_ms.max(self.cur_delay_ms.abs());
            }
        }
    }
    /// Average input delay over the match, in ms (0 if none measured yet).
    pub fn avg_ms(&self) -> i64 {
        if self.n_delay_samples == 0 {
            0
        } else {
            (self.sum_ms as f64 / self.n_delay_samples as f64).round() as i64
        }
    }
    /// How many delay increases / recoveries were reported this match (one per
    /// completed excursion), matching the live events.
    pub fn increases(&self) -> u32 {
        self.n_increases
    }
    pub fn decreases(&self) -> u32 {
        self.n_decreases
    }
    /// Returns `Some((level_ms, signed_delta_ms))` when a delay excursion completes
    /// (positive = a rise, negative = a recovery), coalescing a continuous move
    /// into one event via [`crate::delay::Excursion`]. Each completed excursion is
    /// counted once, so the summary counts match the live events.
    pub fn check_jump(&mut self, ts: Micros) -> Option<(i64, i64)> {
        if !self.have_delay {
            return None;
        }
        let (level, delta) = self.exc.update(self.cur_delay_ms, ts)?;
        if delta > 0 {
            self.n_increases += 1;
        } else {
            self.n_decreases += 1;
        }
        Some((level, delta))
    }
    /// Worst smoothed input delay seen so far this match, in ms (0 if none yet).
    pub fn peak_ms(&self) -> i64 {
        self.peak_ms
    }

    /// Our client's send-clock deviation in ms (how far our own send schedule is
    /// moving right now), or None before it has settled. Mirrors the client-server
    /// `clocks you` readout; ~0 in steady play, rises when our client falls behind.
    pub fn you_slip_ms(&self) -> Option<i64> {
        self.you_phase.ms()
    }

    /// The opponent's send-clock deviation in ms (their seq vs our arrival clock),
    /// EMA-smoothed. Mirrors the client-server `clocks server` readout.
    pub fn opp_slip_ms(&self) -> Option<i64> {
        self.opp_phase.ms()
    }

    /// Timestamp of the most recent disruption (hold/starve/spike), if any.
    pub fn last_event(&self) -> Option<Micros> {
        self.last_event
    }
    /// Score a completed 1-second throughput bucket: a sustained low (non-zero)
    /// packet rate is a bandwidth cap. Empty buckets are stalls (holds), skipped.
    fn finalize_bucket(&mut self) {
        self.buckets_seen += 1;
        if self.buckets_seen > WARMUP_BUCKETS {
            let c = self.cur_bucket_count;
            if c > 0 && c < RATE_LOW {
                self.m_collapse_s += 1;
                self.m_min_rate = self.m_min_rate.min(c);
            } else if (RATE_LOW..RATE_NOMINAL).contains(&c) {
                // Mild, sustained rate reduction (below 54/s but not a collapse): a
                // frame-rate-modulation throttle. No packet is anomalous — the stream
                // is just paced slightly slow, which accrues into the clock gap.
                self.m_throttle_s += 1;
                self.m_throttle_sum += c;
            }
        }
    }
    /// Snapshot of the match-wide signals, for the post-match summary.
    pub fn report(&self) -> P2pReport {
        P2pReport {
            holds: self.m_holds,
            starvations: self.m_starv,
            spikes: self.m_spikes,
            bunches: self.m_bunch,
            dups: self.m_dups,
            reorder: self.m_reorder,
            collapse_s: self.m_collapse_s,
            min_rate: if self.m_min_rate == u32::MAX {
                0
            } else {
                self.m_min_rate
            },
            throttle_s: self.m_throttle_s,
            throttle_avg: self
                .m_throttle_sum
                .checked_div(self.m_throttle_s)
                .unwrap_or(0),
            cum_stall_ms: self.cum_stall_ms,
            peak_ms: self.rtt_peak,
            baseline_ms: if self.m_baseline == i64::MAX {
                0
            } else {
                self.m_baseline
            },
            worst_loss: self.m_worst_loss,
            lag_switch: self.m_lag_switch,
            have_delay: self.have_delay,
        }
    }

    /// An outgoing game packet (us -> opponent): record our probes and whether
    /// our own client reports being starved of the opponent's frames.
    pub fn on_out(&mut self, d: &[u8], ts: Micros) -> Option<Flash> {
        if !self.enabled || d.len() < 6 || d[0] != 0 || d[1] != 0 {
            return None;
        }
        // Our own send-clock phase: our seq vs our transmit clock (no network noise).
        if let Some(raw) = u16be(d, 2) {
            let seq = self.out_unwrap.push(raw);
            // Re-anchor after a send pause (e.g. half-time) so it isn't read as delay.
            if self.out_prev_ts.is_some_and(|p| (ts - p) / 1000 > PAUSE_MS) {
                self.you_phase.reset();
            }
            self.out_prev_ts = Some(ts);
            self.you_phase.push(ts, seq);
            self.refresh_delay();
        }
        if d[4] & 0x80 != 0 {
            if self.out_probes.len() > MAX_OUTSTANDING {
                self.out_probes.clear();
            }
            if let Some(seq) = u16be(d, 2) {
                self.out_probes.insert(seq, ts);
            }
        }
        // Byte 5 counts ~100 ms units since we last got a peer frame.
        let mut flash = None;
        if d[5] > 0 {
            if !self.in_starv {
                self.p_starv += 1;
                self.m_starv += 1;
                self.last_event = Some(ts);
                flash = Some(Flash::Starve);
            }
            self.in_starv = true;
        } else {
            self.in_starv = false;
        }
        flash
    }

    /// An incoming game packet (opponent -> us): track loss/holds/duplicates and
    /// match probe replies to measure the round-trip.
    pub fn on_in(&mut self, d: &[u8], ts: Micros) -> Option<Flash> {
        if !self.enabled || d.len() < 6 || d[0] != 0 || d[1] != 0 {
            return None;
        }
        let raw = u16be(d, 2)?;
        let seq = self.in_unwrap.push(raw);
        // A real stream pause / resync (a large arrival gap) breaks the seq-vs-clock
        // relationship: re-anchor so the discontinuity doesn't read as multi-second
        // input delay or fire a false SLIP. Sub-pause steering is unaffected.
        let paused = self
            .slip_prev
            .is_some_and(|(pts, _)| (ts - pts) / 1000 > PAUSE_MS);
        if paused {
            self.opp_phase.reset();
        }
        // Opponent send-clock phase: their seq vs our arrival clock.
        self.opp_phase.push(ts, seq);
        self.refresh_delay();
        // SLIP: this packet's sequence moved out of step with the clock — the opponent
        // held frames (seq lagged the clock) or released a burst (seq ran ahead). That
        // is the per-packet gap-steering signature, independent of inter-arrival (a late
        // gap is a HOLD; a seq-vs-clock jump is a SLIP), so it fires even sub-70 ms.
        if !paused {
            if let Some((pts, pseq)) = self.slip_prev {
                let jump = (ts - pts) as f64 / 1000.0 - (seq - pseq) as f64 * SLOT_MS;
                if jump.abs() >= SLIP_MS {
                    self.slip_pending = true;
                    self.m_slip += 1;
                    self.last_event = Some(ts);
                }
            }
        }
        self.slip_prev = Some((ts, seq));
        // Inbound throughput, per 1-second bucket. A sustained low (but non-zero)
        // packet rate is a bandwidth cap; a full stall is a hold, counted below.
        let bucket = ts / 1_000_000;
        if self.cur_bucket == BUCKET_UNSET {
            self.cur_bucket = bucket;
        }
        if bucket != self.cur_bucket {
            self.finalize_bucket();
            self.cur_bucket = bucket;
            self.cur_bucket_count = 0;
        }
        self.cur_bucket_count += 1;
        // Opponent payload size (frame-packing proxy): period + match average,
        // plus a smoothed current value for the overlay.
        let len = d.len() as u64;
        self.p_paylen_sum += len;
        self.p_paylen_n += 1;
        self.m_paylen_sum += len;
        self.m_paylen_n += 1;
        self.cur_paylen = self.cur_paylen * 0.9 + d.len() as f32 * 0.1;
        if self.have_delay {
            self.sum_ms += self.cur_delay_ms;
            self.n_delay_samples += 1;
        }
        let prev_max = self.p_max;
        self.p_first = Some(self.p_first.map_or(seq, |f| f.min(seq)));
        self.p_max = Some(self.p_max.map_or(seq, |m| m.max(seq)));
        let mut flash = None;
        if !self.p_seen.insert(seq) {
            self.p_dups += 1;
            self.m_dups += 1;
            flash = Some(Flash::Dup);
        } else if let Some(m) = prev_max {
            // A newly-seen sequence below the running max arrived out of order
            // (a late/reordered packet, as clumsy's "Out of order" produces).
            if seq < m {
                self.m_reorder += 1;
                flash = Some(Flash::Reorder);
            }
        }
        if let Some(prev) = self.last_in_ts {
            let gap_ms = (ts - prev) / 1000;
            if gap_ms > STALL_MS {
                self.p_holds += 1;
                self.m_holds += 1;
                let excess = (gap_ms - NOMINAL_MS).max(0);
                self.cum_stall_ms += excess;
                self.just_held = true;
                self.last_event = Some(ts);
                flash = Some(Flash::Hold);
            } else if self.just_held && gap_ms < BUNCH_MS {
                self.just_held = false;
                self.m_bunch += 1;
                flash = Some(Flash::Bunch);
            }
        }
        self.last_in_ts = Some(ts);

        // Probe reply: bytes 7-8 echo the probed seq, bytes 9-10 the hold.
        if d[4] & 0x40 != 0 {
            if let (Some(echo), Some(hold)) = (u16be(d, 7), u16be(d, 9)) {
                if let Some(sent) = self.out_probes.remove(&echo) {
                    let net = ((ts - sent) / 1000) - hold as i64;
                    if (0..5000).contains(&net) {
                        self.recent_rtt.push(net);
                        if self.recent_rtt.len() > SMOOTH {
                            self.recent_rtt.remove(0);
                        }
                        let mut s = self.recent_rtt.clone();
                        s.sort_unstable();
                        let rtt_med = s[s.len() / 2];
                        // Round-trip is kept only for the spike / flat-line signatures;
                        // input delay itself is the clock gap (see refresh_delay).
                        self.m_baseline = self.m_baseline.min(rtt_med);
                        self.p_rtts.push(net);
                        self.rtt_peak = self.rtt_peak.max(net);
                        self.p_peak = self.p_peak.max(net);
                        // A round-trip far above the running baseline is a spike.
                        if net >= SPIKE_MS && net >= rtt_med * 3 {
                            self.m_spikes += 1;
                            self.last_event = Some(ts);
                            flash = Some(Flash::Spike);
                        }
                    }
                }
            }
        }
        flash
    }

    /// Summarise the period and reset the per-minute accumulators.
    pub fn take_period(&mut self) -> P2pSummary {
        let (loss_pct, received) = match (self.p_first, self.p_max) {
            (Some(first), Some(max)) if max >= first => {
                let span = (max - first + 1) as f32;
                let recv = self.p_seen.len() as f32;
                (((span - recv).max(0.0)) * 100.0 / span, recv as u32)
            }
            _ => (0.0, 0),
        };
        let rtt_flat = if self.p_rtts.len() >= 2 {
            let mut s = self.p_rtts.clone();
            s.sort_unstable();
            let med = s[s.len() / 2];
            // "flat" = the worst probe this period is not far above the median.
            self.p_peak < med + 25
        } else {
            true
        };
        let floor = if self.p_rtts.is_empty() {
            None
        } else {
            let mut s = self.p_rtts.clone();
            s.sort_unstable();
            Some(s[0])
        };
        let peak = if self.p_rtts.is_empty() {
            None
        } else {
            Some(self.p_peak)
        };
        let out = P2pSummary {
            floor_ms: floor,
            peak_ms: peak,
            loss_pct,
            holds: self.p_holds,
            dups: self.p_dups,
            starvations: self.p_starv,
            in_paylen_avg: if self.p_paylen_n > 0 {
                (self.p_paylen_sum / self.p_paylen_n as u64) as u32
            } else {
                0
            },
            // Only meaningful with enough packets to trust the loss figure.
            drop_with_flat_rtt: received > 100 && loss_pct > 5.0 && rtt_flat,
        };
        self.m_worst_loss = self.m_worst_loss.max(loss_pct);
        if out.drop_with_flat_rtt {
            self.m_lag_switch = true;
        }
        // reset period counters (keep smoothed current delay + match peak)
        self.p_first = None;
        self.p_max = None;
        self.p_seen.clear();
        self.p_dups = 0;
        self.p_holds = 0;
        self.p_starv = 0;
        self.p_paylen_sum = 0;
        self.p_paylen_n = 0;
        self.p_rtts.clear();
        self.p_peak = 0;
        out
    }

    /// Match-wide average opponent payload size, bytes (frame-packing proxy).
    pub fn in_paylen_avg(&self) -> u32 {
        if self.m_paylen_n > 0 {
            (self.m_paylen_sum / self.m_paylen_n as u64) as u32
        } else {
            0
        }
    }
    /// Smoothed current opponent payload size (bytes) for the live overlay.
    pub fn cur_paylen_b(&self) -> u32 {
        self.cur_paylen.round() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(seq: u16) -> Vec<u8> {
        let mut v = vec![0u8; 16];
        v[2..4].copy_from_slice(&seq.to_be_bytes());
        v
    }
    fn probe_out(seq: u16) -> Vec<u8> {
        let mut v = game(seq);
        v[4] = 0x80;
        v
    }
    fn reply_in(seq: u16, echo: u16, hold: u16) -> Vec<u8> {
        let mut v = game(seq);
        v[4] = 0x40;
        v[7..9].copy_from_slice(&echo.to_be_bytes());
        v[9..11].copy_from_slice(&hold.to_be_bytes());
        v
    }

    #[test]
    fn p2p_only() {
        let mut d = P2pDelay::new();
        d.reset(false);
        d.on_in(&reply_in(1, 1, 5), 1000);
        assert!(!d.have_delay());
    }

    #[test]
    fn input_delay_tracks_opponent_clock_and_reflects_a_stall() {
        // Input delay is the opponent's send-clock deviation (not the probe round-trip,
        // and not our own noisy send clock) — so a gap-steering manipulation registers as
        // input delay even with a flat round-trip, and the delay-change detector fires.
        let mut d = P2pDelay::new();
        d.reset(true);
        let slot_us = |i: i64| (i as f64 * (1000.0 / 54.0) * 1000.0) as Micros;
        // Aligned streams: both clocks advance one seq per frame on schedule => ~0 gap.
        for i in 0..30i64 {
            d.on_out(&game(i as u16), slot_us(i));
            d.on_in(&game(i as u16), slot_us(i));
        }
        assert!(
            d.have_delay(),
            "both send clocks settle from the phase gauges"
        );
        assert!(
            d.cur_delay_ms().abs() <= 5,
            "aligned clocks => ~0 input delay, got {}",
            d.cur_delay_ms()
        );
        // Opponent holds frames: their seq freezes while time passes (a one-sided
        // steer with sub-70 ms inter-arrival, so no HOLD). The clock gap must move.
        let base = 30i64;
        for i in 0..40i64 {
            d.on_out(&game((base + i) as u16), slot_us(base + i));
            d.on_in(&game(base as u16), slot_us(base + i)); // frozen seq = stalling
        }
        assert!(
            d.cur_delay_ms().abs() >= 50,
            "an opponent stall must register as input delay, got {}",
            d.cur_delay_ms()
        );
    }

    #[test]
    fn hold_flashes() {
        let mut d = P2pDelay::new();
        d.reset(true);
        assert_eq!(d.on_in(&game(0), 0), None); // first packet, no prior gap
        assert_eq!(d.on_in(&game(1), 100_000), Some(Flash::Hold)); // 100 ms gap
    }

    #[test]
    fn bunch_flashes_after_hold() {
        let mut d = P2pDelay::new();
        d.reset(true);
        d.on_in(&game(0), 0);
        assert_eq!(d.on_in(&game(1), 100_000), Some(Flash::Hold));
        // a sub-9 ms gap right after the hold is a catch-up burst
        assert_eq!(d.on_in(&game(2), 103_000), Some(Flash::Bunch));
    }

    #[test]
    fn starve_flashes_once_per_episode() {
        let mut d = P2pDelay::new();
        d.reset(true);
        let mut v = game(0);
        v[5] = 3; // our client reports it is starved of the opponent's frames
        assert_eq!(d.on_out(&v, 0), Some(Flash::Starve));
        assert_eq!(d.on_out(&v, 1000), None); // still starved: no new flash
    }

    #[test]
    fn spike_flashes_above_baseline() {
        let mut d = P2pDelay::new();
        d.reset(true);
        // establish a ~37 ms baseline
        for i in 0..12u16 {
            d.on_out(&probe_out(i), 0);
            let _ = d.on_in(&reply_in(i + 1000, i, 0), 37_000);
        }
        // a 400 ms round-trip against that baseline is a spike
        d.on_out(&probe_out(50), 0);
        assert_eq!(d.on_in(&reply_in(2000, 50, 0), 400_000), Some(Flash::Spike));
    }

    #[test]
    fn accumulated_lag_counts_stall_excess() {
        let mut d = P2pDelay::new();
        d.reset(true);
        d.on_in(&game(0), 0);
        // 120 ms arrival gap => a hold; lag counted is the excess over one frame.
        // (cum_stall_ms feeds the throttling signature; the displayed update holdup
        // comes from the shared Holdup tracker.)
        d.on_in(&game(1), 120_000);
        assert_eq!(d.report().cum_stall_ms, 120 - NOMINAL_MS);
    }

    #[test]
    fn slip_fires_on_seq_jump_relative_to_clock() {
        // SLIP is the seq-vs-clock jump (hold/release), not a late arrival gap.
        let mut d = P2pDelay::new();
        d.reset(true);
        let us = |i: i64| (i as f64 * (1000.0 / 54.0) * 1000.0) as Micros;
        // Aligned frames: seq advances one per frame time => no slip.
        for i in 0..5i64 {
            d.on_in(&game(i as u16), us(i));
            assert!(!d.took_slip(), "aligned frames are not slips (i={i})");
        }
        // A burst: the sequence jumps far ahead of the clock within one frame time.
        d.on_in(&game(10), us(5));
        assert!(d.took_slip(), "a seq burst relative to the clock is a SLIP");
        assert_eq!(d.slip_count(), 1);
        assert!(!d.took_slip(), "took_slip clears after reading");
    }

    #[test]
    fn a_pause_is_not_a_slip() {
        // A real stream pause / resync (large gap) re-anchors the phase and must not
        // register as a SLIP (which is sub-pause seq-vs-clock steering).
        let mut d = P2pDelay::new();
        d.reset(true);
        let us = |i: i64| (i as f64 * (1000.0 / 54.0) * 1000.0) as Micros;
        for i in 0..10i64 {
            d.on_in(&game(i as u16), us(i));
            let _ = d.took_slip();
        }
        // 2 s pause, then the stream resumes with the sequence continuing.
        d.on_in(&game(10), us(9) + 2_000_000);
        assert!(
            !d.took_slip(),
            "a pause/resync must not be counted as a SLIP"
        );
    }

    #[test]
    fn clean_match_names_no_cheats() {
        let r = P2pReport {
            holds: 1,
            cum_stall_ms: 200,
            peak_ms: 60,
            baseline_ms: 55,
            worst_loss: 0.2,
            have_delay: true,
            ..Default::default()
        };
        assert!(likely_cheats(&r, 600).is_empty());
    }

    #[test]
    fn throttled_match_names_methods() {
        // The 66bba214 capture: 109 holds, 37 starvations, delay peaks to 208 ms.
        let r = P2pReport {
            holds: 109,
            starvations: 37,
            spikes: 4,
            bunches: 20,
            dups: 0,
            reorder: 0,
            collapse_s: 0,
            min_rate: 0,
            throttle_s: 0,
            throttle_avg: 0,
            cum_stall_ms: 16_200,
            peak_ms: 208,
            baseline_ms: 56,
            worst_loss: 0.0,
            lag_switch: false,
            have_delay: true,
        };
        let c = likely_cheats(&r, 24 * 60);
        assert_eq!(c.len(), 3);
        assert!(c[0].1.contains("throttling"));
        assert!(c[1].1.contains("latency"));
        assert!(c[2].1.contains("starvation"));
    }

    #[test]
    fn lag_switch_named() {
        let r = P2pReport {
            lag_switch: true,
            ..Default::default()
        };
        let c = likely_cheats(&r, 600);
        assert!(c.iter().any(|s| s.1.contains("Lag switch")));
    }

    #[test]
    fn duplicate_flashes_and_counts() {
        let mut d = P2pDelay::new();
        d.reset(true);
        assert_eq!(d.on_in(&game(5), 0), None);
        assert_eq!(d.on_in(&game(5), 1000), Some(Flash::Dup)); // same seq again
        assert_eq!(d.report().dups, 1);
    }

    #[test]
    fn reorder_flashes_and_counts() {
        let mut d = P2pDelay::new();
        d.reset(true);
        assert_eq!(d.on_in(&game(5), 0), None);
        assert_eq!(d.on_in(&game(3), 1000), Some(Flash::Reorder)); // 3 arrives after 5
        assert_eq!(d.report().reorder, 1);
    }

    #[test]
    fn throughput_collapse_counts() {
        let mut d = P2pDelay::new();
        d.reset(true);
        // ~30 packets/s (below the ~54/s nominal) across several seconds.
        let mut seq = 0u16;
        for sec in 0..9i64 {
            for i in 0..30i64 {
                d.on_in(&game(seq), sec * 1_000_000 + i * 33_000);
                seq += 1;
            }
        }
        let r = d.report();
        assert!(r.collapse_s >= 1, "collapse_s={}", r.collapse_s);
        assert!(
            r.min_rate > 0 && r.min_rate < RATE_LOW,
            "min_rate={}",
            r.min_rate
        );
    }

    #[test]
    fn bandwidth_cap_named() {
        let r = P2pReport {
            collapse_s: 8,
            min_rate: 28,
            have_delay: true,
            ..Default::default()
        };
        assert!(likely_cheats(&r, 600)
            .iter()
            .any(|s| s.1.contains("Bandwidth cap")));
    }

    #[test]
    fn frame_rate_modulation_named() {
        // A mild, sustained sub-54/s rate with near-zero loss is frame-rate modulation —
        // the method that survives a SLIP/hold-and-release filter (no anomalous packets).
        let r = P2pReport {
            throttle_s: 60,
            throttle_avg: 51,
            worst_loss: 0.1,
            have_delay: true,
            ..Default::default()
        };
        assert!(likely_cheats(&r, 600)
            .iter()
            .any(|s| s.1.contains("Frame-rate modulation")));
        // Loss present => frames were dropped, not withheld by slowing: not this signature.
        let lossy = P2pReport {
            throttle_s: 60,
            throttle_avg: 51,
            worst_loss: 5.0,
            have_delay: true,
            ..Default::default()
        };
        assert!(!likely_cheats(&lossy, 600)
            .iter()
            .any(|s| s.1.contains("Frame-rate modulation")));
    }

    #[test]
    fn last_event_set_on_hold() {
        let mut d = P2pDelay::new();
        d.reset(true);
        assert_eq!(d.last_event(), None);
        d.on_in(&game(0), 0);
        d.on_in(&game(1), 100_000); // a hold
        assert_eq!(d.last_event(), Some(100_000));
    }

    #[test]
    fn duplication_and_reordering_named() {
        let r = P2pReport {
            dups: 400,
            reorder: 300,
            have_delay: true,
            ..Default::default()
        };
        let c = likely_cheats(&r, 10 * 60);
        assert!(c.iter().any(|s| s.1.contains("duplication")));
        assert!(c.iter().any(|s| s.1.contains("reordering")));
    }

    #[test]
    fn loss_and_dup_accounting() {
        let mut d = P2pDelay::new();
        d.reset(true);
        let mut ts = 0i64;
        // seqs 0..200 but drop every 10th; duplicate seq 3 once.
        for s in 0..200u16 {
            if s % 10 == 7 {
                continue; // dropped
            }
            ts += 18_518;
            d.on_in(&game(s), ts);
        }
        d.on_in(&game(3), ts + 1000); // duplicate
        let p = d.take_period();
        assert!(p.loss_pct > 8.0 && p.loss_pct < 12.0, "~10% loss");
        assert_eq!(p.dups, 1);
    }

    #[test]
    fn hold_detection() {
        let mut d = P2pDelay::new();
        d.reset(true);
        d.on_in(&game(0), 0);
        d.on_in(&game(1), 200_000); // 200 ms gap => a hold
        d.on_in(&game(2), 218_000);
        let p = d.take_period();
        assert_eq!(p.holds, 1);
    }
}
