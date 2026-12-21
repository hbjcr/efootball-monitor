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

use crate::overlay::Flash;
use crate::util::Micros;
use std::collections::{HashMap, HashSet};

const SMOOTH: usize = 12; // probes arrive ~every 5 s; smooth a few
const STALL_MS: i64 = 70; // inbound arrival gap counted as a hold/stall
const BUNCH_MS: i64 = 9; // a gap this short right after a stall = catch-up burst
const SPIKE_MS: i64 = 150; // probe RTT at/above this (and ≫ baseline) = a spike
const MAX_OUTSTANDING: usize = 256;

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
    pub delay_ms: Option<i64>,
    pub peak_ms: Option<i64>,
    pub loss_pct: f32,
    pub holds: u32,
    pub dups: u32,
    pub starvations: u32,
    /// High one-sided loss while the round-trip stayed flat (lag-switch-like).
    pub drop_with_flat_rtt: bool,
}

pub struct P2pDelay {
    enabled: bool,
    out_probes: HashMap<u16, Micros>,
    recent_rtt: Vec<i64>,
    cur_delay_ms: i64,
    have_delay: bool,
    peak_ms: i64,
    // per-period accumulators
    in_unwrap: Unwrap,
    last_in_ts: Option<Micros>,
    p_first: Option<i64>,
    p_max: Option<i64>,
    p_seen: HashSet<i64>,
    p_dups: u32,
    p_holds: u32,
    p_starv: u32,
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
            have_delay: false,
            peak_ms: 0,
            in_unwrap: Unwrap::default(),
            last_in_ts: None,
            p_first: None,
            p_max: None,
            p_seen: HashSet::new(),
            p_dups: 0,
            p_holds: 0,
            p_starv: 0,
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
    /// Worst smoothed input delay seen so far this match, in ms (0 if none yet).
    pub fn peak_ms(&self) -> i64 {
        self.peak_ms
    }

    /// An outgoing game packet (us -> opponent): record our probes and whether
    /// our own client reports being starved of the opponent's frames.
    pub fn on_out(&mut self, d: &[u8], ts: Micros) -> Option<Flash> {
        if !self.enabled || d.len() < 6 || d[0] != 0 || d[1] != 0 {
            return None;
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
        self.p_first = Some(self.p_first.map_or(seq, |f| f.min(seq)));
        self.p_max = Some(self.p_max.map_or(seq, |m| m.max(seq)));
        if !self.p_seen.insert(seq) {
            self.p_dups += 1;
        }
        let mut flash = None;
        if let Some(prev) = self.last_in_ts {
            let gap_ms = (ts - prev) / 1000;
            if gap_ms > STALL_MS {
                self.p_holds += 1;
                self.just_held = true;
                flash = Some(Flash::Hold);
            } else if self.just_held && gap_ms < BUNCH_MS {
                self.just_held = false;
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
                        self.cur_delay_ms = s[s.len() / 2];
                        self.have_delay = true;
                        self.p_rtts.push(net);
                        self.peak_ms = self.peak_ms.max(net);
                        self.p_peak = self.p_peak.max(net);
                        // A round-trip far above the running baseline is a spike.
                        if net >= SPIKE_MS && net >= self.cur_delay_ms * 3 {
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
        let delay = if self.p_rtts.is_empty() {
            None
        } else {
            let mut s = self.p_rtts.clone();
            s.sort_unstable();
            Some(s[s.len() / 2])
        };
        let peak = if self.p_rtts.is_empty() {
            None
        } else {
            Some(self.p_peak)
        };
        let out = P2pSummary {
            delay_ms: delay,
            peak_ms: peak,
            loss_pct,
            holds: self.p_holds,
            dups: self.p_dups,
            starvations: self.p_starv,
            // Only meaningful with enough packets to trust the loss figure.
            drop_with_flat_rtt: received > 100 && loss_pct > 5.0 && rtt_flat,
        };
        // reset period counters (keep smoothed current delay + match peak)
        self.p_first = None;
        self.p_max = None;
        self.p_seen.clear();
        self.p_dups = 0;
        self.p_holds = 0;
        self.p_starv = 0;
        self.p_rtts.clear();
        self.p_peak = 0;
        out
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
    fn probe_rtt_net_of_hold() {
        let mut d = P2pDelay::new();
        d.reset(true);
        // Send a probe at t=0, reply arrives 100 ms later reporting a 20 ms hold
        // => net round-trip 80 ms.
        d.on_out(&probe_out(500), 0);
        d.on_in(&reply_in(501, 500, 20), 100_000);
        assert!(d.have_delay());
        assert_eq!(d.cur_delay_ms(), 80);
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
        v[5] = 3; // opponent reports it is not receiving our frames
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
