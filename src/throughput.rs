//! Per-direction byte-rate ("KB/s") tracker for the stream you send and the
//! stream you receive, so a cap on either side's *send* rate shows up as a
//! sustained low throughput you can read directly.
//!
//! Scope note: this measures how many bytes each side is *sending*. In P2P the
//! inbound stream is the opponent's own upload, so `in` is literally their send
//! rate. In client-server the inbound stream is the Konami relay, not the
//! opponent, so `in` is the server's downstream, not the opponent's true rate.
//! A classic download-throttle caps the cheater's *receive* side, which you
//! cannot see here; this catches a cap/throttle on what they *send*.
//!
//! 1-second buckets; KB = 1024 bytes.

use crate::util::Micros;

/// Ignore the first few 1-s buckets: the connection ramps up and the first
/// bucket is usually partial, which would otherwise look like a low floor.
const WARMUP_SECS: u64 = 3;

#[derive(Default)]
struct Dir {
    start: Micros,
    bucket_bytes: u64,
    cur_kbps: f32,
    sum_bytes: u64,
    secs: u64,
    seen: u64,
    min_kbps: f32,
    max_kbps: f32,
}

impl Dir {
    fn add(&mut self, bytes: u64, ts: Micros) {
        if self.start == 0 {
            self.start = ts;
        }
        // Close every elapsed 1-second bucket. An empty bucket (a full stall) is
        // reported as 0 KB/s for the live reading but does not drag the sustained
        // floor, which tracks only seconds that actually carried traffic.
        while ts.saturating_sub(self.start) >= 1_000_000 {
            let kbps = self.bucket_bytes as f32 / 1024.0;
            self.cur_kbps = kbps;
            self.sum_bytes += self.bucket_bytes;
            self.secs += 1;
            self.seen += 1;
            if self.seen > WARMUP_SECS {
                self.max_kbps = self.max_kbps.max(kbps);
                if self.bucket_bytes > 0 {
                    self.min_kbps = if self.min_kbps == 0.0 {
                        kbps
                    } else {
                        self.min_kbps.min(kbps)
                    };
                }
            }
            self.start += 1_000_000;
            self.bucket_bytes = 0;
        }
        self.bucket_bytes += bytes;
    }

    fn avg_kbps(&self) -> f32 {
        if self.secs == 0 {
            0.0
        } else {
            self.sum_bytes as f32 / 1024.0 / self.secs as f32
        }
    }
}

/// Byte-rate for both directions of the game stream.
#[derive(Default)]
pub struct Throughput {
    out: Dir,
    inb: Dir,
}

impl Throughput {
    pub fn new() -> Self {
        Self::default()
    }
    /// Account bytes you sent (your uploads).
    pub fn add_out(&mut self, bytes: u64, ts: Micros) {
        self.out.add(bytes, ts);
    }
    /// Account bytes you received (opponent's upload in P2P; relay in C-S).
    pub fn add_in(&mut self, bytes: u64, ts: Micros) {
        self.inb.add(bytes, ts);
    }
    /// Most recent completed 1-second reading, KB/s.
    pub fn out_kbps(&self) -> f32 {
        self.out.cur_kbps
    }
    pub fn in_kbps(&self) -> f32 {
        self.inb.cur_kbps
    }
    /// Match average, KB/s.
    pub fn out_avg(&self) -> f32 {
        self.out.avg_kbps()
    }
    pub fn in_avg(&self) -> f32 {
        self.inb.avg_kbps()
    }
    /// Sustained floor: lowest non-stall second seen (after warmup), KB/s.
    pub fn out_min(&self) -> f32 {
        self.out.min_kbps
    }
    pub fn in_min(&self) -> f32 {
        self.inb.min_kbps
    }
    /// True once at least one full second has been measured on either side.
    pub fn have(&self) -> bool {
        self.out.secs > 0 || self.inb.secs > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_rate_reads_back() {
        // 10 packets of ~1024 B each second = ~10 KB/s, for 10 s.
        let mut t = Throughput::new();
        let mut ts = 0i64;
        for _s in 0..10 {
            for _p in 0..10 {
                t.add_in(1024, ts);
                ts += 100_000; // 10 packets spread across the second
            }
        }
        // Flush the last bucket.
        t.add_in(0, ts + 1_000_000);
        assert!(
            (t.in_avg() - 10.0).abs() <= 1.5,
            "avg ~10 KB/s, got {}",
            t.in_avg()
        );
        assert!(t.have());
    }

    #[test]
    fn floor_tracks_a_sustained_dip_not_a_stall() {
        let mut t = Throughput::new();
        let mut ts = 0i64;
        // Warm up + steady ~10 KB/s for 5 s.
        for _s in 0..5 {
            t.add_out(10 * 1024, ts);
            ts += 1_000_000;
        }
        // One second capped low (~3 KB/s).
        t.add_out(3 * 1024, ts);
        ts += 1_000_000;
        // Back to steady, then flush.
        t.add_out(10 * 1024, ts);
        ts += 1_000_000;
        t.add_out(0, ts);
        assert!(
            t.out_min() > 0.0 && t.out_min() <= 4.0,
            "floor caught the ~3 KB/s dip, got {}",
            t.out_min()
        );
    }
}
