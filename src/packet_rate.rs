//! Game packets received per second, out of the 54 expected, and how many are clean.
//!
//! A packet is clean when its timing and sequence are normal. It is not when it
//! is a SLIP (40 ms or more off its schedule), a HOLD (it ends a gap over 70 ms),
//! a duplicate, or out of order. The rules match hbjcr/efootball-anticheat, so
//! both tools show the same numbers for the same traffic. Works in both modes.

use crate::util::Micros;
use std::collections::BTreeSet;

/// Game packets each side sends per second.
pub const EXPECTED: u32 = 54;
const SLOT_US: f64 = 1_000_000.0 / EXPECTED as f64;
const SLIP_US: f64 = 40_000.0;
const HOLD_US: Micros = 70_000;
/// Past this the sequence-vs-clock comparison is re-anchored.
const PAUSE_US: Micros = 250_000;
/// Past this the stream was idle, not held.
const IDLE_US: Micros = 3_000_000;
/// A sequence further behind than this is a restarted counter, not a late packet.
const REORDER_WINDOW: i64 = 256;
/// So are this many consecutive +1 steps behind the newest sequence.
const RESTART_RUN: u32 = 10;
const SECOND: Micros = 1_000_000;

#[derive(Default)]
pub struct PacketRate {
    base: i64,
    last_raw: Option<u16>,
    newest: Option<(Micros, i64)>,
    last_ts: Micros,
    last_seq: i64,
    behind_run: u32,
    seen: BTreeSet<i64>,
    second_start: Micros,
    bucket: (u32, u32),
    current: Option<(u32, u32)>,
    sum: (u64, u64),
    seconds: u64,
    /// Empty seconds since the last packet; averaged in only if more arrive.
    empty: u64,
}

/// The stream sequence of an inbound game packet, for both modes.
pub fn sequence(d: &[u8]) -> Option<u16> {
    match (d.first()?, d.get(1)?) {
        (0x00, 0x00) if d.len() >= 6 => Some(u16::from_be_bytes([d[2], d[3]])),
        (0xf1, 0x88) if d.len() >= 11 => {
            Some(0xffff - (u16::from_be_bytes([d[9], d[10]]) ^ 0x113f))
        }
        _ => None,
    }
}

impl PacketRate {
    /// Close every second that has ended. Call it for any packet, so a stalled
    /// stream reads 0 instead of keeping its last value.
    pub fn tick(&mut self, ts: Micros) {
        if self.second_start == 0 {
            return;
        }
        while ts - self.second_start >= SECOND {
            self.current = Some(self.bucket);
            self.sum.0 += self.bucket.0 as u64;
            self.sum.1 += self.bucket.1 as u64;
            self.empty += 1;
            if self.bucket.0 > 0 {
                self.seconds += self.empty;
                self.empty = 0;
            }
            self.bucket = (0, 0);
            self.second_start += SECOND;
        }
    }

    /// Count an inbound game packet.
    pub fn on_in(&mut self, raw: u16, ts: Micros) {
        if self.second_start == 0 {
            self.second_start = ts;
        }
        self.tick(ts);
        let clean = self.is_clean(raw, ts);
        self.bucket.0 += 1;
        self.bucket.1 += clean as u32;
    }

    fn is_clean(&mut self, raw: u16, ts: Micros) -> bool {
        if let Some(p) = self.last_raw {
            if raw < p && p - raw > 30000 {
                self.base += 65536;
            } else if raw > p && raw - p > 30000 {
                self.base -= 65536;
            }
        }
        self.last_raw = Some(raw);
        let seq = raw as i64 + self.base;
        let Some((newest_ts, newest_seq)) = self.newest else {
            self.anchor(ts, seq, true);
            (self.last_ts, self.last_seq) = (ts, seq);
            return true;
        };
        let gap = ts - self.last_ts;
        let delta = seq - newest_seq;
        self.behind_run = if delta <= 0 && seq == self.last_seq + 1 {
            self.behind_run + 1
        } else {
            0
        };
        (self.last_ts, self.last_seq) = (ts, seq);
        let restarted = delta < -REORDER_WINDOW || self.behind_run >= RESTART_RUN;
        if restarted || gap > PAUSE_US {
            self.anchor(ts, seq, true);
            return restarted || gap > IDLE_US;
        }
        let slip = ((ts - newest_ts) as f64 - delta as f64 * SLOT_US).abs() >= SLIP_US;
        let repeated = self.seen.contains(&seq);
        if delta > 0 {
            self.anchor(ts, seq, false);
        } else {
            self.seen.insert(seq);
        }
        !(slip || repeated || delta < 0 || gap > HOLD_US)
    }

    fn anchor(&mut self, ts: Micros, seq: i64, reset: bool) {
        self.newest = Some((ts, seq));
        if reset {
            self.behind_run = 0;
            self.seen.clear();
        }
        self.seen.insert(seq);
        while self.seen.first().is_some_and(|&s| s < seq - REORDER_WINDOW) {
            self.seen.pop_first();
        }
    }

    /// Game packets received, and clean ones, in the last full second. `None` before the first.
    pub fn current(&self) -> Option<(u32, u32)> {
        self.current
    }

    /// Average from the first to the last second with packets, received and clean.
    /// `None` before the first full second.
    pub fn average(&self) -> Option<(f64, f64)> {
        (self.seconds > 0).then(|| {
            let s = self.seconds as f64;
            (self.sum.0 as f64 / s, self.sum.1 as f64 / s)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed (sequence, ms) pairs, then close the second.
    fn count(items: impl IntoIterator<Item = (u16, f64)>) -> (u32, u32) {
        let mut r = PacketRate::default();
        for (seq, ms) in items {
            r.on_in(seq, 1_000_000 + (ms * 1000.0) as Micros);
        }
        r.tick(1_000_000 + SECOND);
        r.current().unwrap()
    }
    fn steady(n: u16) -> Vec<(u16, f64)> {
        (0..n).map(|i| (i, i as f64 * 1000.0 / 54.0)).collect()
    }

    #[test]
    fn clean_stream_is_all_clean() {
        assert_eq!(count(steady(54)), (54, 54));
    }

    #[test]
    fn duplicate_and_swapped_packets_are_not_clean() {
        let mut s = steady(54);
        s.insert(21, (20, s[20].1 + 1.0));
        assert_eq!(count(s), (55, 54));
        let mut s = steady(54);
        s[20].1 = s[21].1 + 0.1;
        s.swap(20, 21);
        assert_eq!(count(s), (54, 53));
    }

    #[test]
    fn only_the_packet_that_ends_a_hold_is_not_clean() {
        let mut s = steady(54);
        for (i, p) in s[20..30].iter_mut().enumerate() {
            p.1 = 540.0 + i as f64 * 0.5;
        }
        assert_eq!(count(s), (54, 53));
    }

    #[test]
    fn a_stalled_stream_reads_zero() {
        let mut r = PacketRate::default();
        for (seq, ms) in steady(54) {
            r.on_in(seq, 1_000_000 + (ms * 1000.0) as Micros);
        }
        r.tick(3_000_000);
        assert_eq!(r.current(), Some((0, 0)));
        assert_eq!(r.average(), Some((54.0, 54.0)), "a stream that ended");
        r.on_in(54, 3_000_000);
        r.tick(4_000_000);
        assert_eq!(
            r.average(),
            Some((55.0 / 3.0, 54.0 / 3.0)),
            "a stall inside it"
        );
    }

    #[test]
    fn a_restarted_counter_does_not_stay_dirty() {
        let mut r = PacketRate::default();
        let at = |i: i64| 1_000_000 + i * 18_518;
        for i in 0..200 {
            r.on_in(i as u16, at(i));
        }
        for i in 200..400 {
            r.on_in((i - 100) as u16, at(i));
        }
        r.tick(at(400));
        assert_eq!(r.current().map(|(t, c)| t - c), Some(0));
    }

    #[test]
    fn sequence_is_read_in_both_modes() {
        assert_eq!(sequence(&[0, 0, 0x12, 0x34, 0, 0]), Some(0x1234));
        let raw = (0xffffu16 - 777) ^ 0x113f;
        let mut d = [0u8; 12];
        (d[0], d[1]) = (0xf1, 0x88);
        d[9..11].copy_from_slice(&raw.to_be_bytes());
        assert_eq!(sequence(&d), Some(777));
        assert_eq!(sequence(&[0, 0, 1]), None);
        assert_eq!(sequence(&[0xf0, 0x88, 0, 0, 0, 0]), None);
    }
}
