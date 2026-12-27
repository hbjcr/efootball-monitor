//! Match detection and statistics. See `docs/PROTOCOL.md` for the wire format.
//!
//! Classification is done on the first two UDP payload bytes (big endian),
//! ignoring datagrams sent from the STUN ports 3478/5478:
//!
//! | type             | kind | meaning                                                         |
//! |------------------|------|-----------------------------------------------------------------|
//! | 0xe660 (local→)  | CS   | relay pairing: remember the time                                |
//! | 0xf088 (→local)  | CS   | first server reply ⇒ client-server match, latency = now − e660  |
//! | 0xf188 (→local)  | CS   | relayed game data, byte 9 = group id (256 messages per group)   |
//! | 0x080b / 0x090b  | P2P  | match request / response ⇒ peer-to-peer match                   |
//! | 0x080c / 0x090c  | P2P  | keep-alive; bytes 8..20 = transaction id ⇒ round-trip time       |
//! | 0x0000 (→local)  | P2P  | game data, byte 2 = group id; 100 messages ⇒ session started    |
//! | UDP len 10 on 5521/10000/30000/50000 | in-game speed test (see `speed.rs`)        |

use crate::packet_rate::EXPECTED;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use crate::geo::GeoDb;
use crate::hooks::{Hooks, Val};
use crate::packet::UdpPacket;
use crate::speed::{is_speed_port, SpeedServers};
use crate::util::{
    fmt_clock, fmt_duration, fmt_full, fmt_hm, fmt_hms, fmt_ms, out, rule, sparkline, status_line,
    verdict, Micros, BOLD, DIM, GREEN, RED, RESET, YELLOW,
};

pub const PORT_ICMP_ONLY: u16 = 5735; // 0x1667: probe with ICMP instead of TCP
const STUN_PORTS: [u16; 2] = [3478, 5478];

pub struct Config {
    pub overlay_file: Option<PathBuf>,
    /// `None` = do not write a match log (replays).
    pub match_log: Option<PathBuf>,
    /// Matches at or above this latency (ms) are flagged as far.
    pub max_ping: i64,
    /// Print IP addresses and ports (hidden by default, e.g. for streamers).
    pub show_ip: bool,
    /// Ring the terminal bell when the input delay or clock drift increases (live play).
    pub sound: bool,
    /// Commands to run on each event (`--hook`); empty disables hooks.
    pub hook: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            overlay_file: None,
            match_log: None,
            max_ping: 120,
            show_ip: false,
            sound: false,
            hook: Vec::new(),
        }
    }
}

/// Number of samples kept for the live ping graph.
const GRAPH_LEN: usize = 30;
/// Seconds of match time covered by each recap line.
const RECAP_SECS: i64 = 60;

/// One finished match, in a stable text form used by replays and regression tests.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchSummary {
    pub p2p: bool,
    pub ip: String,
    pub port: u16,
    pub duration_s: i64,
    pub initial: i64,
    pub samples: i64,
    pub min: i64,
    pub avg: i64,
    pub max: i64,
    pub max_loss: f32,
}

impl std::fmt::Display for MatchSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mode = if self.p2p {
            "peer-peer"
        } else {
            "client-server"
        };
        write!(f, "match {mode} remote={}:{}", self.ip, self.port)?;
        if !self.p2p {
            write!(f, " provider=\"{}\"", crate::cloud::describe(&self.ip))?;
        }
        write!(
            f,
            " duration={}s initial={}ms samples={} min={}ms avg={}ms max={}ms max_loss={:.1}%",
            self.duration_s,
            self.initial,
            self.samples,
            self.min,
            self.avg,
            self.max,
            self.max_loss
        )
    }
}

/// Current match.
#[derive(Default, Clone)]
pub struct MatchInfo {
    pub ip: String,
    pub port: u16,
    pub local_ip: String,
    pub local_port: u16,
    pub area: String,
    pub p2p: bool,
    pub active: bool,
    pub start: Micros,
    pub print_count: u32,
    pub initial: i64,
    pub current: i64,
    pub min: i64,
    pub max: i64,
    pub sum: i64,
    pub samples: i64,
    pub avg: i64,
    pub max_loss: f32,
    pub loss: f32,
    /// The initial latency has been added to the statistics.
    pub initial_counted: bool,
}

#[derive(Default)]
struct P2pStats {
    req_ts: Micros,
    req_tid: [u8; 12],
    session_started: bool,
    major_ip: String,
    group: Option<u8>,
    group_count: i32,
    zero_v4: u32,
    zero_v6: u32,
    stun_ticks: u32,
    // The first group we observe started before capture did, so it is always
    // partial; skip its loss calc and only count groups seen start-to-end.
    baseline_done: bool,
}

#[derive(Default)]
struct PspStats {
    active: bool,
    e660_ts: Micros,
    group: u8,
    group_count: i32,
    // See P2pStats::baseline_done — the first group is partial.
    baseline_done: bool,
}

pub struct Monitor {
    pub cfg: Config,
    pub local_ips: Vec<String>,
    pub geo: GeoDb,
    pub speed: SpeedServers,
    pub info: MatchInfo,
    p2p: P2pStats,
    psp: PspStats,
    p2p_loss_prev: f32,
    psp_loss_prev: f32,
    /// Named signatures already announced live this match, so each is reported
    /// once on detection rather than repeated every recap.
    announced: std::collections::HashSet<&'static str>,
    /// Byte-rate of both directions of the game stream (your send and theirs).
    throughput: crate::throughput::Throughput,
    /// Game packets received per second, and how many were clean, both modes.
    packet_rate: crate::packet_rate::PacketRate,
    /// Count of engine sync/resync windows seen this match (both modes).
    sync_events: u32,
    last_p2p: Micros,
    last_psp: Micros,
    /// Last packet time and opponent IP of the most recent P2P match, to spot a
    /// quick reconnect to the same opponent (a disconnect/void attempt).
    last_end_stream_ts: Micros,
    last_end_ip: String,
    /// Last times a control block (pause/subs, a >218 B game packet) and an engine
    /// sync window were seen, so a drift step can be labelled by what was happening.
    last_ctrl_ts: Micros,
    last_sync_ts: Micros,
    /// Both clocks' slip at the previous drift step, to say which one moved.
    prev_cli_slip: i64,
    prev_srv_slip: i64,
    match_count: u32,
    /// Recent latency samples for the live graph.
    graph: Vec<i64>,
    /// Samples since the last recap line, and when that period started.
    recap: Vec<i64>,
    recap_start: Micros,
    recap_loss: f32,
    /// The last sample was a spike (alert once per spike, not every second).
    in_spike: bool,
    probe_ticks: u32,
    /// Current time: the last packet timestamp or tick, whichever is later.
    now: Micros,
    /// Experimental: how far the server's clock and ours moved apart (client-server only).
    delay: crate::delay::DelayTracker,
    /// Experimental: how fast the relay echoes our inputs (client-server only).
    echo: crate::echo::EchoTracker,
    /// Start of the current clock-drift recap period (match time).
    delay_recap_start: Micros,
    /// Update holdup — accumulated inbound dead air, both modes.
    holdup: crate::holdup::Holdup,
    /// Clock-regulation (sawtooth) detector — both modes, fed from the clocks.
    regulator: crate::regulator::Regulator,
    /// Last match-second the regulator was sampled (steady ~1 Hz).
    last_reg_s: i64,
    /// Second of the last SLIP hook, so the per-packet SLIP event is coalesced to at
    /// most one hook per second and cannot flood the hook worker.
    last_slip_hook_s: i64,
    /// Whether the regulation call-out has been announced live this match (once).
    reg_announced: bool,
    /// Cycle count already flashed on the overlay, so each new instance flashes once.
    reg_flashed_cycles: u32,
    /// Last clock gap (you − opp/server) we flashed, so each step change flashes once.
    last_gap_ms: Option<i64>,
    /// Experimental: input delay and stream manipulation (peer-to-peer only).
    p2p_delay: crate::p2p_delay::P2pDelay,
    /// Start of the current peer-to-peer recap period (match time).
    p2p_delay_recap_start: Micros,
    /// Full-resolution inter-arrival jitter of the inbound stream (both modes).
    jitter: crate::jitter::Jitter,
    /// Runs user commands on events (`--hook`); off the capture thread.
    hooks: Hooks,
    /// Matches finished so far.
    pub finished: Vec<MatchSummary>,
    /// Always-on-top window (`--overlay`).
    pub overlay: Option<crate::overlay::Overlay>,
}

impl Monitor {
    pub fn new(cfg: Config, local_ips: Vec<String>, geo: GeoDb, speed: SpeedServers) -> Self {
        let hooks = Hooks::new(cfg.hook.clone());
        Self {
            cfg,
            local_ips,
            geo,
            speed,
            info: MatchInfo::default(),
            p2p: P2pStats::default(),
            psp: PspStats::default(),
            p2p_loss_prev: 0.0,
            psp_loss_prev: 0.0,
            announced: std::collections::HashSet::new(),
            throughput: crate::throughput::Throughput::new(),
            packet_rate: Default::default(),
            sync_events: 0,
            last_p2p: 0,
            last_psp: 0,
            last_end_stream_ts: 0,
            last_end_ip: String::new(),
            last_ctrl_ts: 0,
            last_sync_ts: 0,
            prev_cli_slip: 0,
            prev_srv_slip: 0,
            match_count: 1,
            graph: Vec::new(),
            recap: Vec::new(),
            recap_start: 0,
            recap_loss: 0.0,
            in_spike: false,
            probe_ticks: 0,
            now: 0,
            delay: crate::delay::DelayTracker::new(),
            echo: crate::echo::EchoTracker::new(),
            delay_recap_start: 0,
            holdup: crate::holdup::Holdup::default(),
            regulator: crate::regulator::Regulator::default(),
            last_reg_s: 0,
            last_slip_hook_s: 0,
            reg_announced: false,
            reg_flashed_cycles: 0,
            last_gap_ms: None,
            p2p_delay: crate::p2p_delay::P2pDelay::new(),
            p2p_delay_recap_start: 0,
            jitter: crate::jitter::Jitter::default(),
            hooks,
            finished: Vec::new(),
            overlay: None,
        }
    }

    /// Fire a monitor event to the user's `--hook` command(s), with the current
    /// match context (mode, remote, port) plus the given fields. No-op unless a
    /// hook is configured; never blocks the capture thread.
    fn hook(&self, event: &'static str, ts: Micros, mut fields: Vec<(&'static str, Val)>) {
        if !self.hooks.enabled() {
            return;
        }
        let i = &self.info;
        let mut base = vec![
            (
                "mode",
                Val::Str(if i.p2p { "peer-peer" } else { "client-server" }.into()),
            ),
            ("remote", Val::Str(i.ip.clone())),
            ("port", Val::Int(i.port as i64)),
        ];
        base.append(&mut fields);
        self.hooks.fire(event, ts, &base);
    }

    /// RFC 1918 addresses are always local (covers a
    /// port-mirrored console); otherwise compare with the host's addresses,
    /// ignoring the last 3 characters of the candidate.
    pub fn is_local(&self, ip: &str) -> bool {
        if ip.len() <= 4 {
            return false;
        }
        if let Ok(std::net::IpAddr::V4(a)) = ip.parse() {
            if a.is_private() {
                return true;
            }
        }
        let n = ip.len() - 3;
        self.local_ips
            .iter()
            .any(|l| l.as_bytes().get(..n) == Some(&ip.as_bytes()[..n]))
    }

    // ---- overlay

    fn write_overlay(&self, content: &str) {
        if let Some(p) = &self.cfg.overlay_file {
            let _ = std::fs::write(p, content);
        }
    }

    /// Experimental reading in ms for the overlay: clock drift (client-server)
    /// or probe round-trip net of the opponent's hold (peer-to-peer).
    fn overlay_delay_ms(&self) -> Option<i64> {
        if self.info.p2p {
            self.p2p_delay
                .have_delay()
                .then(|| self.p2p_delay.cur_delay_ms())
        } else {
            self.delay.valid().then(|| self.delay.cur_ms())
        }
    }

    /// Forward a transient P2P event to the overlay's event lights.
    fn overlay_flash(&self, f: Option<crate::overlay::Flash>) {
        if let (Some(o), Some(k)) = (&self.overlay, f) {
            o.flash(k);
        }
    }

    pub fn update_overlay(&self) {
        let i = &self.info;
        if let Some(o) = &self.overlay {
            o.show(crate::overlay::Status::Match {
                p2p: i.p2p,
                provider: if i.p2p {
                    String::new()
                } else {
                    crate::cloud::describe(&i.ip)
                },
                area: i.area.clone(),
                ip: i.ip.clone(),
                port: i.port,
                latency: if i.current > 0 { i.current } else { i.initial },
                loss: i.loss,
                delay_ms: self.overlay_delay_ms(),
                // Update holdup (both modes): live windowed inbound dead air.
                lag_ms: Some(self.holdup.recent_ms()),
                packets: self.packet_rate.current(),
                kbps_in: self.throughput.in_kbps(),
                kbps_out: self.throughput.out_kbps(),
                opp_pkt_b: if i.p2p {
                    self.p2p_delay.cur_paylen_b()
                } else {
                    0
                },
                clk_cli_ms: if i.p2p {
                    self.p2p_delay.you_slip_ms()
                } else {
                    self.delay.client_slip_ms()
                },
                clk_srv_ms: if i.p2p {
                    self.p2p_delay.opp_slip_ms()
                } else {
                    self.delay.server_slip_ms()
                },
                reg_cycles: self.regulator.cycles(),
                reg_period_ms: self.regulator.period_ms(),
            });
        }
        if self.cfg.overlay_file.is_none() {
            return;
        }
        let delay_txt = match self.overlay_delay_ms() {
            Some(ms) => format!(" {} {ms}ms", crate::overlay::delay_label(i.p2p)),
            None => String::new(),
        };
        let elapsed = (self.now - i.start) / 1_000_000;
        let mode = if i.p2p { "peer-peer" } else { "client-server" };
        if elapsed < 91 {
            self.write_overlay(&format!(
                "{} {}:{} {}ms {:.1}%loss{}\n{}",
                mode, i.ip, i.port, i.current, i.loss, delay_txt, i.area
            ));
        } else {
            self.write_overlay(&format!(
                "{}  {}ms {:.1}%{} ",
                self.geo.city(&i.ip),
                i.current,
                i.loss,
                delay_txt
            ));
        }
    }

    // ---- dispatch

    pub fn on_packet(&mut self, p: &UdpPacket, ts: Micros) {
        self.now = self.now.max(ts);
        if self.info.active {
            self.packet_rate.tick(ts);
        }
        let src = p.src.to_string();
        let dst = p.dst.to_string();
        if p.udp_len == 10 && (is_speed_port(p.sport) || is_speed_port(p.dport)) {
            self.speed_handler(&src, p.sport, &dst, p.dport, p.payload, ts);
            return;
        }
        if STUN_PORTS.contains(&p.sport) || p.payload.len() < 2 {
            return;
        }
        let msg = u16::from_be_bytes([p.payload[0], p.payload[1]]);
        let mut is_game = false;
        if is_psp_msg(msg) {
            self.last_psp = ts;
            self.psp_handler(&src, p.sport, &dst, p.dport, p.payload, ts);
            // Uses the packet's real length, so truncated captures work too.
            if msg == 0xf188 && self.psp.active && !self.is_local(&src) {
                self.echo.on_download(p.udp_len, ts);
            }
            is_game = true;
        } else if is_p2p_msg(msg) {
            self.last_p2p = ts;
            self.p2p_handler(&src, p.sport, &dst, p.dport, p.payload, ts);
            is_game = true;
        }
        // Upload game data carries the client sequence for the clock-drift metric.
        // Its message type varies per match, so it is matched by flow (local ->
        // the current relay server) rather than by type. This is how the C-S
        // outbound stream is recognised, so it must count toward the send rate too.
        if self.psp.active
            && self.is_local(&src)
            && dst == self.info.ip
            && p.dport == self.info.port
        {
            self.delay.on_upload(p.payload, ts);
            self.echo.on_upload(p.udp_len, ts);
            is_game = true;
        }
        // Account each game packet's wire bytes exactly once (the flag dedups a
        // packet that matched both a message type and the upload flow).
        if is_game {
            self.account_bytes(&src, p.udp_len, ts);
        }
        self.sample_regulator(ts);
    }

    /// Feed the clock-regulation detector at a steady ~1 Hz with the two current
    /// send-clock deviations for this mode (you vs server in C-S, you vs opp in P2P).
    fn sample_regulator(&mut self, ts: Micros) {
        if !self.info.active {
            return;
        }
        let s = ts / 1_000_000;
        if s <= self.last_reg_s {
            return;
        }
        self.last_reg_s = s;
        // P2P has no accumulation, so its signature is the deviation sawtooth (you
        // vs opp). C-S banks the delay into a ratcheting LEVEL, which the deviation
        // gauge smooths away — so there we feed the drift level itself (vs a 0
        // baseline): it drops low at stoppages and is driven back up each cycle,
        // the same converge→one-sided-spike shape the detector looks for.
        if self.info.p2p {
            self.regulator.sample(
                self.p2p_delay.you_slip_ms(),
                self.p2p_delay.opp_slip_ms(),
                ts,
            );
        } else if self.delay.valid() {
            self.regulator.sample_level(Some(self.delay.cur_ms()), ts);
        }
        // Clock-gap change: the induced delay stepping. A gap-steering cheat moves it in
        // steps too small to trip HOLD/SYNC/SPIKE, so this flashes/hooks each step so the
        // movement is visible as it happens. In P2P the signal is the opponent's clock
        // (same as input delay); our own send clock is local stutter, not the cheat, and
        // is left out. In C-S it is the client-vs-server drift gap.
        const GAP_STEP_MS: i64 = 100;
        let gap = if self.info.p2p {
            self.p2p_delay.opp_slip_ms()
        } else {
            match (self.delay.client_slip_ms(), self.delay.server_slip_ms()) {
                (Some(y), Some(o)) => Some(y - o),
                _ => None,
            }
        };
        if let Some(g) = gap {
            match self.last_gap_ms {
                Some(prev) if (g - prev).abs() >= GAP_STEP_MS => {
                    let delta = g - prev;
                    self.last_gap_ms = Some(g);
                    self.overlay_flash(Some(if delta > 0 {
                        crate::overlay::Flash::GapUp
                    } else {
                        crate::overlay::Flash::GapDown
                    }));
                    self.hook(
                        "clock_gap_change",
                        ts,
                        vec![("delta_ms", Val::Int(delta)), ("total_ms", Val::Int(g))],
                    );
                }
                None => self.last_gap_ms = Some(g),
                _ => {}
            }
        }
        // Announce the regulation call-out live (once), the moment it confirms —
        // so it reaches the console and any --hook, not just the match summary.
        if !self.reg_announced && self.regulator.confirmed() {
            self.reg_announced = true;
            let shape = if self.info.p2p { "sawtooth" } else { "ratchet" };
            out(format!(
                "  {RED}!{RESET} {} CONFIRMED automated network manipulation - clock regulation ({shape}), {} cycles, ~{}s cycle, one-sided\n",
                fmt_hm(ts),
                self.regulator.cycles(),
                self.regulator.period_ms() / 1000,
            ));
            self.hook(
                "network_manipulation",
                ts,
                vec![
                    ("shape", Val::Str(shape.into())),
                    ("cycles", Val::Int(self.regulator.cycles() as i64)),
                    ("period_ms", Val::Int(self.regulator.period_ms())),
                    ("floor_ms", Val::Int(self.regulator.floor_ms())),
                    ("amp_ms", Val::Int(self.regulator.amp_ms())),
                    (
                        "drives",
                        Val::Str(
                            if self.regulator.driving_you() {
                                "you"
                            } else {
                                "other"
                            }
                            .into(),
                        ),
                    ),
                ],
            );
        }
        // Flash the overlay for each new manipulation instance once confirmed, so it
        // shows live like the packet events — not only as the persistent indicator line.
        if self.regulator.confirmed() {
            let c = self.regulator.cycles();
            if c > self.reg_flashed_cycles {
                self.reg_flashed_cycles = c;
                self.overlay_flash(Some(crate::overlay::Flash::Manip));
            }
        }
    }

    /// Tally a game packet's wire bytes toward the send-rate meter: outbound when
    /// it came from us, inbound otherwise. Active matches only, so the per-match
    /// averages and floor are clean.
    fn account_bytes(&mut self, src: &str, udp_len: u16, ts: Micros) {
        if !self.info.active {
            return;
        }
        // udp_len already includes the 8-byte UDP header; add the IPv4 header so
        // this approximates what a bandwidth limiter actually caps (wire bytes).
        let wire = udp_len as u64 + 20;
        // A game packet larger than in-play size is a control block (pause,
        // substitutions, halftime); remember when, to label drift steps.
        if udp_len > 218 {
            self.last_ctrl_ts = ts;
        }
        if self.is_local(src) {
            self.throughput.add_out(wire, ts);
        } else {
            self.throughput.add_in(wire, ts);
        }
    }

    fn speed_handler(
        &mut self,
        src: &str,
        sport: u16,
        dst: &str,
        dport: u16,
        d: &[u8],
        ts: Micros,
    ) {
        if d.len() != 2 {
            return;
        }
        let id = u16::from_be_bytes([d[0], d[1]]);
        if is_speed_port(dport) {
            self.speed.on_request(dst, dport, id, ts, &self.geo);
        } else if is_speed_port(sport) {
            self.speed.on_response(src, id, ts);
        }
    }

    // ---- client-server matches

    fn psp_handler(&mut self, src: &str, sport: u16, dst: &str, dport: u16, d: &[u8], ts: Micros) {
        let src_local = self.is_local(src);
        match u16::from_be_bytes([d[0], d[1]]) {
            0xe660 if src_local => {
                if !self.psp.active {
                    self.psp.e660_ts = ts;
                }
            }
            0xf088 if !src_local => {
                if !self.psp.active && self.psp.e660_ts != 0 {
                    let delay = (ts - self.psp.e660_ts) / 1000;
                    self.match_start(src, sport, dst, dport, false, delay);
                    self.update_overlay();
                    self.print_new_match();
                }
            }
            0xf188 if !src_local => {
                self.delay_on_download(d, ts);
                let Some(&g) = d.get(9) else { return };
                if !self.psp.active {
                    self.psp.active = true;
                    self.psp.group = g;
                    self.psp.group_count = 0;
                    self.match_start(src, sport, dst, dport, false, 0);
                    self.print_new_match();
                }
                if g == self.psp.group {
                    self.psp.group_count += 1;
                } else {
                    let prev = self.psp.group_count;
                    if !self.psp.baseline_done {
                        // First group started before we did; don't count it as loss.
                        self.psp.baseline_done = true;
                    } else {
                        let rate = (256 - prev) as f32 / 256.0 * 100.0;
                        if prev > 10 {
                            self.info.loss = rate;
                            self.update_match_info(0, rate);
                            if (self.psp_loss_prev - rate).abs() > 4.0 && self.info.active {
                                self.loss_alert(ts, rate, self.psp_loss_prev);
                                self.psp_loss_prev = rate;
                            }
                        }
                    }
                    self.psp.group = g;
                    self.psp.group_count = 1;
                }
            }
            _ => {}
        }
    }

    // ---- peer-to-peer matches

    fn p2p_handler(&mut self, src: &str, sport: u16, dst: &str, dport: u16, d: &[u8], ts: Micros) {
        match u16::from_be_bytes([d[0], d[1]]) {
            0x0000 => {
                if self.is_local(src) {
                    let f = self.p2p_delay.on_out(d, ts);
                    self.overlay_flash(f);
                } else {
                    self.handle_game_data(src, sport, dst, dport, d, ts);
                    self.p2p_delay_on_in(d, ts);
                }
            }
            0x080b | 0x090b => {
                let major = &self.p2p.major_ip;
                if major.is_empty() || src == major || dst == major {
                    self.handle_stun(src, sport, dst, dport, d, ts);
                }
            }
            0x080c | 0x090c => self.handle_stun(src, sport, dst, dport, d, ts),
            _ => {}
        }
    }

    fn handle_stun(&mut self, src: &str, sport: u16, dst: &str, dport: u16, d: &[u8], ts: Micros) {
        let src_local = self.is_local(src);
        if src_local && self.is_local(dst) {
            return;
        }
        match u16::from_be_bytes([d[0], d[1]]) {
            0x090b if !src_local => self.match_start(src, sport, dst, dport, true, 0),
            0x080b if src_local => self.match_start(dst, dport, src, sport, true, 0),
            0x080c if src_local => {
                if let Some(t) = d.get(8..20) {
                    self.p2p.req_ts = ts;
                    self.p2p.req_tid.copy_from_slice(t);
                }
            }
            0x090c if !src_local => {
                if d.get(8..20) != Some(&self.p2p.req_tid[..]) || self.p2p.req_ts == 0 {
                    return;
                }
                let delay = (ts - self.p2p.req_ts) / 1000;
                if !self.p2p.session_started {
                    self.p2p.stun_ticks = 0;
                    self.match_start(src, sport, dst, dport, true, delay);
                    self.update_overlay();
                    self.print_new_match();
                } else {
                    self.update_match_info(delay, 0.0);
                    self.print_sample(delay);
                    self.p2p.stun_ticks += 1;
                }
            }
            _ => {}
        }
    }

    fn handle_game_data(
        &mut self,
        src: &str,
        sport: u16,
        dst: &str,
        dport: u16,
        d: &[u8],
        _ts: Micros,
    ) {
        let Some(&g) = d.get(2) else { return };
        if self.p2p.group != Some(g) {
            if self.p2p.group.is_some() {
                if !self.p2p.baseline_done {
                    // First group started before we did; don't count it as loss.
                    self.p2p.baseline_done = true;
                } else {
                    let received = self.p2p.group_count;
                    let rate = (256 - received) as f32 * 100.0 / 256.0;
                    if received > 10 {
                        self.info.loss = rate;
                        self.update_match_info(0, rate);
                        if (rate - self.p2p_loss_prev).abs() > 4.0 && self.info.active {
                            self.loss_alert(self.now, rate, self.p2p_loss_prev);
                            self.p2p_loss_prev = rate;
                        }
                    }
                }
            }
            self.p2p.group = Some(g);
            self.p2p.group_count = 0;
        }
        self.p2p.group_count += 1;
        let zeros = if src.contains(':') {
            self.p2p.zero_v6 += 1;
            self.p2p.zero_v6
        } else {
            self.p2p.zero_v4 += 1;
            self.p2p.zero_v4
        };
        if zeros < 100 {
            return;
        }
        if self.p2p.major_ip.is_empty() {
            if self.info.ip != src && self.info.print_count > 0 {
                out(format!(
                    "  {YELLOW}!{RESET} Opponent address changed: {}\n",
                    self.place(src, 0, true)
                ));
            }
            self.info.ip = src.into();
            self.info.area = self.geo.area(src);
            self.p2p.major_ip = src.into();
        }
        if !self.p2p.session_started {
            self.p2p.session_started = true;
            self.match_start(src, sport, dst, dport, true, 0);
            self.print_new_match();
        }
    }

    // ---- match bookkeeping

    fn match_start(
        &mut self,
        ip: &str,
        port: u16,
        local: &str,
        local_port: u16,
        p2p: bool,
        delay: i64,
    ) {
        if !self.info.active {
            self.delay.reset(p2p);
            self.echo = crate::echo::EchoTracker::new();
            self.delay_recap_start = 0;
            self.p2p_delay.reset(p2p);
            self.p2p_delay_recap_start = 0;
            self.holdup.reset(); // both modes
            self.regulator.reset(true); // both modes
            self.last_reg_s = 0;
            self.last_slip_hook_s = 0;
            self.reg_announced = false;
            self.reg_flashed_cycles = 0;
            self.last_gap_ms = None;
            self.jitter = crate::jitter::Jitter::default();
            self.announced.clear();
            self.throughput = crate::throughput::Throughput::new();
            self.packet_rate = Default::default();
            self.sync_events = 0;
        }
        let i = &self.info;
        if !i.ip.is_empty() && i.ip != ip && i.print_count > 0 {
            out(format!(
                "  {YELLOW}!{RESET} Switching to {}\n",
                self.place(ip, port, self.info.p2p)
            ));
        }
        let i = &mut self.info;
        i.ip = ip.into();
        i.area = self.geo.area(ip);
        i.local_ip = local.into();
        i.port = port;
        i.local_port = local_port;
        i.p2p = p2p;
        i.start = self.now;
        i.active = true;
        if delay != 0 {
            // The game may do several handshakes: keep the first one as the initial latency.
            if i.initial == 0 {
                i.initial = delay;
                i.initial_counted = false;
            }
            i.current = delay;
        }
    }

    pub fn update_match_info(&mut self, latency: i64, loss: f32) {
        let i = &mut self.info;
        if latency > 0 {
            i.current = latency;
            i.sum += latency;
            i.samples += 1;
            i.avg = i.sum / i.samples;
            if i.initial == 0 {
                i.initial = latency;
            }
        }
        i.max = i.max.max(latency);
        if i.min == 0 || (latency > 0 && latency < i.min) {
            i.min = latency;
        }
        if loss > i.max_loss {
            i.max_loss = loss;
        }
    }

    /// Where a remote address is: location, cloud provider, and the address with `--show-ip`.
    fn place(&self, ip: &str, port: u16, force_ip: bool) -> String {
        let area = self.geo.area(ip);
        let cloud = crate::cloud::describe(ip);
        let mut s = format!("{BOLD}{area}{RESET}");
        if crate::cloud::lookup(ip).is_some() && cloud != area {
            s.push_str(&format!(" ({cloud})"));
        }
        if self.cfg.show_ip || force_ip {
            if ip.contains(':') {
                s.push_str(&format!("  {DIM}[{ip}]:{port}{RESET}"));
            } else {
                s.push_str(&format!("  {DIM}{ip}:{port}{RESET}"));
            }
        }
        s
    }

    fn loss_alert(&self, ts: Micros, rate: f32, prev: f32) {
        let color = if rate > prev { YELLOW } else { DIM };
        out(format!(
            "  {color}!{RESET} {} packet loss {rate:.1}% (was {prev:.1}%)\n",
            fmt_hms(ts)
        ));
        self.draw_status();
        self.hook(
            "loss_change",
            ts,
            vec![
                ("loss_pct", Val::Float(rate as f64)),
                ("prev_pct", Val::Float(prev as f64)),
            ],
        );
    }

    /// Match header, printed once when a match is detected.
    fn print_new_match(&mut self) {
        let first = self.info.print_count == 0;
        self.info.print_count += 1;
        if self.info.initial > 0 && !self.info.initial_counted {
            self.info.initial_counted = true;
            let initial = self.info.initial;
            self.update_match_info(initial, 0.0);
        }
        if !first {
            return;
        }
        self.graph.clear();
        self.recap.clear();
        self.recap_start = self.now;
        self.recap_loss = 0.0;
        self.in_spike = false;
        let i = &self.info;
        let n = self.match_count;
        self.match_count += 1;
        // Say clearly whose location this is: in client-server the opponent is hidden behind the server.
        let (mode, whose) = if i.p2p {
            (
                format!("Peer-to-peer {DIM}(direct link to your opponent){RESET}"),
                "Opponent:",
            )
        } else {
            (
                format!("Client-server {DIM}(you and your opponent both play through this server){RESET}"),
                "Server:  ",
            )
        };
        let ping = if i.initial > 0 {
            format!(
                "{}   {}",
                fmt_ms(i.initial),
                verdict(i.initial, self.cfg.max_ping)
            )
        } else {
            format!("{DIM}measuring...{RESET}")
        };
        let mut s = format!(
            "\n{}\n  {mode}\n  {whose} {}\n  Ping:     {ping}\n",
            rule(&format!("Match {n} - {}", fmt_hms(self.now))),
            self.place(&i.ip, i.port, i.p2p)
        );
        if i.p2p && i.area == "unknown" && !self.geo.is_loaded() {
            s.push_str(&format!(
                "  {DIM}(add the IP2Location files to see where your opponent is){RESET}\n"
            ));
        }
        // A fresh P2P stream to the same opponent seconds after the last one ended
        // is a reconnect, not a new game - the hallmark of a disconnect/void attempt.
        if i.p2p && self.last_end_stream_ts > 0 && self.last_end_ip == i.ip {
            let gap = (self.now - self.last_end_stream_ts) / 1_000_000;
            if (0..20).contains(&gap) {
                s.push_str(&format!(
                    "  {YELLOW}!{RESET} Reconnect after a {gap}s disconnect to the same opponent - likely a void/disconnect attempt, not a new match\n"
                ));
            }
        }
        if self.cfg.show_ip {
            s.push_str(&format!(
                "  {DIM}you: {}:{}{RESET}\n",
                i.local_ip, i.local_port
            ));
        }
        s.push('\x07');
        out(s);
        self.hook(
            "match_start",
            self.now,
            vec![("initial_ping_ms", Val::Int(self.info.initial))],
        );
    }

    /// Adds a latency sample to the live graph.
    fn print_sample(&mut self, ms: i64) {
        if self.recap_start == 0 {
            self.recap_start = self.now;
        }
        if (self.now - self.recap_start) / 1_000_000 >= RECAP_SECS {
            self.print_recap();
        }
        self.graph.push(ms);
        if self.graph.len() > GRAPH_LEN {
            self.graph.remove(0);
        }
        self.recap.push(ms);
        self.recap_loss = self.recap_loss.max(self.info.loss);

        let spike = ms >= self.cfg.max_ping && ms < 1000;
        if spike && !self.in_spike {
            out(format!(
                "  {YELLOW}!{RESET} {} ping spike {}\n",
                fmt_hms(self.now),
                fmt_ms(ms)
            ));
            self.hook("ping_spike", self.now, vec![("ping_ms", Val::Int(ms))]);
        }
        self.in_spike = spike;
        self.draw_status();
    }

    /// One permanent line with the exact figures of the last period.
    fn print_recap(&mut self) {
        if let Some((min, avg, max)) = stats(&self.recap) {
            let lost = self.recap.iter().filter(|&&ms| ms >= 1000).count();
            let mut s = format!(
                "  {DIM}{}{RESET}  ping avg {} ({min}-{max}), loss {:.1}%",
                fmt_hm(self.recap_start),
                fmt_ms(avg),
                self.recap_loss
            );
            if lost > 0 {
                s.push_str(&format!(", {lost} s without answer"));
            }
            s.push('\n');
            out(s);
        }
        self.recap.clear();
        self.recap_start = self.now;
        self.recap_loss = self.info.loss;
    }

    /// Updates the clock-drift tracker from a server game packet and prints a
    /// permanent recap line once per minute of match time. Packet-driven, so it
    /// also works in replay (where there is no active latency probe).
    fn delay_on_download(&mut self, d: &[u8], ts: Micros) {
        self.delay.on_download(d, ts);
        self.holdup.on_inbound(ts); // C-S: relay download dead air
        self.count_packet(d, ts);

        if let Some(pause_ms) = self.jitter.on_in(ts) {
            self.note_sync(ts, pause_ms);
        }
        if !self.delay.valid() {
            return;
        }
        // Surface each sustained change in the clock drift as it happens, labelled
        // with which clock moved and what was happening (a pause, a sync, or open
        // play — an unexplained step in open play is the one worth a closer look).
        if let Some((cur, delta)) = self.delay.check_jump(ts) {
            let ctx = self.drift_context(ts, delta);
            out(self.delay_change_line(ts, cur, delta, &ctx));
            self.overlay_flash(Some(delay_flash(self.info.p2p, delta)));
            let clean = ctx
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .to_string();
            self.hook(
                "delay_change",
                ts,
                vec![
                    // Consistent with the user-facing label; the `mode` field (c-s)
                    // and the context clause carry the send-clock-drift mechanism.
                    ("metric", Val::Str("input_delay".into())),
                    ("delta_ms", Val::Int(delta)),
                    ("current_ms", Val::Int(cur)),
                    ("context", Val::Str(clean)),
                ],
            );
        }
        if self.delay_recap_start == 0 {
            self.delay_recap_start = ts;
        }
        if (ts - self.delay_recap_start) / 1_000_000 >= RECAP_SECS {
            let (floor, peak) = self.delay.take_period_range_ms();
            let echo = self.echo_clause();
            let jit = self.jitter_clause();
            let tp = self.throughput_clause();
            out(format!(
                "  {DIM}{}{RESET}  input delay — floor {floor} ms · peak {peak} ms{echo}{jit}{tp}\n",
                fmt_hm(ts),
            ));
            self.delay_recap_start = ts;
            let elapsed = (ts - self.info.start) / 1_000_000;
            let mut found = self.cs_signatures(elapsed);
            found.extend(self.throughput_signature());
            self.announce_new(ts, &found);
        }
    }

    /// Input echo for the current recap period: "" until it was first seen this
    /// match, `--` for a minute without a clear reading (pause, dead balls).
    fn echo_clause(&mut self) -> String {
        match self.echo.take_period() {
            Some(e) => format!("  ·  input echo ~{} ms (max {})", e.median, e.max),
            None if self.echo.have() => "  ·  input echo --".to_string(),
            None => String::new(),
        }
    }

    /// A live input-delay (P2P) or clock-drift (C-S) change line: increased or recovered, with the current total.
    /// Rings the terminal bell on any sustained change (up or down) when sound is on.
    fn delay_change_line(&self, ts: Micros, cur: i64, delta: i64, ctx: &str) -> String {
        let sign = if delta > 0 { "+" } else { "−" };
        let bell = if self.cfg.sound { "\x07" } else { "" };
        format!(
            "{bell}  {YELLOW}!{RESET} {} {} change: {sign}{} ms → now {cur} ms{ctx}\n",
            fmt_hm(ts),
            crate::overlay::delay_label(self.info.p2p),
            delta.abs(),
        )
    }

    /// A clause for a client-server drift step: which send clock moved (compared
    /// with the last step) and what was happening at the time. Empty if the slips
    /// are not measured yet. Observational — it never asserts a cause.
    fn drift_context(&mut self, ts: Micros, delta: i64) -> String {
        let (Some(cli), Some(srv)) = (self.delay.client_slip_ms(), self.delay.server_slip_ms())
        else {
            return String::new();
        };
        let dcli = (cli - self.prev_cli_slip).abs();
        let dsrv = (srv - self.prev_srv_slip).abs();
        self.prev_cli_slip = cli;
        self.prev_srv_slip = srv;
        let _ = delta;
        let whose = if dsrv >= dcli {
            "server clock moved"
        } else {
            "your clock moved"
        };
        let near = |ev: Micros| ev != 0 && ts >= ev && ts - ev <= 3_000_000;
        let when = if near(self.last_ctrl_ts) {
            "during a pause"
        } else if near(self.last_sync_ts) {
            "at a sync window"
        } else {
            "in open play"
        };
        format!("  ({whose}, {when})")
    }

    /// Named signatures on the client-server leg. You see the Konami relay's fixed
    /// tick, not the opponent, so the one thing readable here is clock drift: the
    /// ping stays flat while the server's clock and ours sit far apart or keep
    /// separating. The wording states the measurement only. What causes the drift,
    /// and whether it is felt as delay, is not known (see `delay.rs`).
    fn cs_signatures(&self, elapsed: i64) -> Vec<crate::p2p_delay::Signature> {
        let mut v: Vec<crate::p2p_delay::Signature> = Vec::new();
        if !self.delay.valid() || elapsed < 60 {
            return v;
        }
        let i = &self.info;
        // "Flat ping" = little loss and an average that sits close to the floor, so
        // the drift is not just a bad line. Without it the signature can't be
        // separated from ordinary congestion, so we don't claim it.
        if !ping_looks_flat(i.min, i.avg, i.max_loss, i.samples) {
            return v;
        }
        let avg = self.delay.avg_ms();
        let peak = self.delay.peak_ms();
        let floor = self.delay.floor_ms();
        let inc = self.delay.increases() as i64;
        let dec = self.delay.decreases() as i64;
        // Sustained (time-averaged) elevation is what separates lasting drift from
        // a transient warm-up spike; peak alone would false-positive on a kickoff
        // sweep. Three triggers, from plainest to the sensitive ones you asked for:
        //  1. large sustained drift; 2. sustained drift well above its own floor;
        //  3. a net upward ratchet (more rises than recoveries) = drift that is not
        //     being recovered.
        let heavy = avg >= 80;
        let above_floor = avg >= 30 && avg >= floor.max(1) * 3;
        let ratchet = inc - dec >= 3 && peak >= 60 && avg >= 30;
        if heavy || above_floor || ratchet {
            let why = if heavy {
                "sustained high"
            } else if above_floor {
                "sustained well above its floor"
            } else {
                "ratcheting up without recovering"
            };
            v.push((
                "clock_drift",
                format!(
                    "Input delay - ping flat (~{} ms avg, {}-{} ms) but the server's clock and yours moved apart (send-clock drift), {why}: avg {} ms, peak {} ms, floor {} ms, {} rises vs {} recoveries. Cause and effect on play not known",
                    i.avg, i.min, i.max, avg, peak, floor, inc, dec,
                ),
            ));
        }
        v
    }

    /// Prints any signature not yet announced this match as a live `!` line, once
    /// on detection (cadence: announce-once, then it only reappears in the summary).
    /// Surface an engine sync/resync window as a live event: a `!` log line and
    /// an overlay flash, plus a match tally for the summary. `pause_ms` is how
    /// long the stream paused before the catch-up burst.
    fn note_sync(&mut self, ts: Micros, pause_ms: u32) {
        self.sync_events += 1;
        self.last_sync_ts = ts;
        out(format!(
            "  {YELLOW}!{RESET} {} sync window - engine resync (stream paused ~{pause_ms} ms, then caught up)\n",
            fmt_hm(ts)
        ));
        self.overlay_flash(Some(crate::overlay::Flash::Sync));
        self.hook(
            "sync_window",
            ts,
            vec![("pause_ms", Val::Int(pause_ms as i64))],
        );
    }

    fn announce_new(&mut self, ts: Micros, found: &[crate::p2p_delay::Signature]) {
        for (kind, msg) in found {
            if self.announced.insert(kind) {
                out(format!(
                    "  {YELLOW}!{RESET} {} signature: {msg}\n",
                    fmt_hm(ts)
                ));
                self.hook(
                    "signature",
                    ts,
                    vec![
                        ("kind", Val::Str((*kind).to_string())),
                        ("message", Val::Str(msg.clone())),
                    ],
                );
            }
        }
    }

    /// Both-sides send-rate readout for a recap line: your uploads and the stream
    /// you receive (opponent in P2P, relay in C-S), as match avg and sustained
    /// floor in KB/s. "" until a full second has been measured.
    fn throughput_clause(&self) -> String {
        if !self.throughput.have() {
            return String::new();
        }
        let whose = if self.info.p2p { "opp" } else { "srv" };
        let packets = match self.packet_rate.average() {
            Some((received, clean)) => {
                format!("  ·  game packets/s avg: received {received:.1}/{EXPECTED}, clean {clean:.1}/{EXPECTED}")
            }
            None => String::new(),
        };
        format!(
            "  ·  you {:.2} KB/s (floor {:.2}), {whose} {:.2} KB/s (floor {:.2}){packets}",
            self.throughput.out_avg(),
            self.throughput.out_min(),
            self.throughput.in_avg(),
            self.throughput.in_min(),
        )
    }

    fn count_packet(&mut self, d: &[u8], ts: Micros) {
        if let Some(seq) = crate::packet_rate::sequence(d) {
            self.packet_rate.on_in(seq, ts);
        }
    }

    /// A send-rate-cap signature: the opponent's stream sits sustained well below
    /// your own send rate, the footprint of an outbound throttle on their side.
    /// P2P only - in C-S the inbound is the relay, not the opponent, so an
    /// asymmetry there is expected and says nothing about the opponent.
    fn throughput_signature(&self) -> Option<crate::p2p_delay::Signature> {
        if !self.info.p2p || !self.throughput.have() {
            return None;
        }
        let out_avg = self.throughput.out_avg();
        let in_avg = self.throughput.in_avg();
        let in_min = self.throughput.in_min();
        // Conservative: needs a real baseline from your side and their average
        // below half of yours, so symmetric healthy play (both ~10 KB/s) is silent.
        if out_avg >= 5.0 && in_avg > 0.0 && in_avg < out_avg * 0.5 {
            Some((
                "send_rate_cap",
                format!(
                    "Possible send-rate cap - opponent sent avg {in_avg:.1} KB/s (floor {in_min:.1}) while you sent {out_avg:.1} KB/s; their outbound is held well below yours",
                ),
            ))
        } else {
            None
        }
    }

    /// Formats the inbound-stream jitter for the current recap period, or "" if
    /// there were too few samples. Timing-only, so it survives the encrypted
    /// payload and works in both match modes.
    fn jitter_clause(&mut self) -> String {
        match self.jitter.take_period() {
            Some(j) => {
                let mut s = format!(
                    "  ·  jitter ±{:.1} ms (99% within {:.0} ms)",
                    j.jitter_ms, j.p99_ms
                );
                if j.micro_stalls > 0 {
                    s += &format!(
                        ", {} late packet{}",
                        j.micro_stalls,
                        if j.micro_stalls == 1 { "" } else { "s" }
                    );
                }
                if j.bunch_pct >= 3.0 {
                    s += &format!(", {:.0}% in bursts", j.bunch_pct);
                }
                s
            }
            None => String::new(),
        }
    }

    /// Updates the peer-to-peer tracker from an opponent game packet and prints a
    /// per-minute line (input delay + opponent-stream health), plus an alert for
    /// one-sided loss with a flat round-trip. Packet-driven, so it works in replay.
    fn p2p_delay_on_in(&mut self, d: &[u8], ts: Micros) {
        self.holdup.on_inbound(ts); // P2P: opponent stream dead air
        self.count_packet(d, ts);
        let f = self.p2p_delay.on_in(d, ts);
        self.overlay_flash(f);
        // SLIP fires in addition to any arrival-level flash above: it is the seq-vs-clock
        // gap-steering signature, so it can coincide with (or occur without) a HOLD.
        if self.p2p_delay.took_slip() {
            self.overlay_flash(Some(crate::overlay::Flash::Slip));
            // Coalesce the SLIP hook to at most once per second (the flash is per packet)
            // so a dense run of slips can't flood the hook worker and drop match_end.
            let sec = ts / 1_000_000;
            if sec != self.last_slip_hook_s {
                self.last_slip_hook_s = sec;
                self.hook(
                    "slip",
                    ts,
                    vec![("total", Val::Int(self.p2p_delay.slip_count() as i64))],
                );
            }
        }
        if let Some((cur, delta)) = self.p2p_delay.check_jump(ts) {
            out(self.delay_change_line(ts, cur, delta, ""));
            self.overlay_flash(Some(delay_flash(self.info.p2p, delta)));
            self.hook(
                "delay_change",
                ts,
                vec![
                    ("metric", Val::Str("input_delay".into())),
                    ("delta_ms", Val::Int(delta)),
                    ("current_ms", Val::Int(cur)),
                ],
            );
        }
        if let Some(pause_ms) = self.jitter.on_in(ts) {
            self.note_sync(ts, pause_ms);
        }
        if self.p2p_delay_recap_start == 0 {
            self.p2p_delay_recap_start = ts;
        }
        if (ts - self.p2p_delay_recap_start) / 1_000_000 < RECAP_SECS {
            return;
        }
        let s = self.p2p_delay.take_period();
        let delay = match (s.floor_ms, s.peak_ms) {
            (Some(f), Some(p)) => format!("input delay — floor {f} ms · peak {p} ms"),
            (Some(f), None) => format!("input delay — floor {f} ms"),
            _ => "input delay --".to_string(),
        };
        let mut extra = format!("opp stream: loss {:.1}%", s.loss_pct);
        if s.holds > 0 {
            extra += &format!(", {} holds", s.holds);
        }
        // Single source for the displayed "update holdup": the shared Holdup tracker
        // (same value the overlay and summary use), not p2p_delay's own stall counter.
        let lag = self.holdup.total_ms();
        if lag > 0 {
            extra += &format!(", update holdup {lag} ms");
        }
        let slips = self.p2p_delay.slip_count();
        if slips > 0 {
            extra += &format!(", {slips} slips");
        }
        if s.dups > 0 {
            extra += &format!(", {} dup", s.dups);
        }
        if s.starvations > 0 {
            extra += &format!(", {} starve", s.starvations);
        }
        // Observational metric (not a verdict): opponent packet size, surfaced
        // so the player can watch the frame-packing trend.
        if s.in_paylen_avg > 0 {
            extra += &format!("  ·  opp pkt {} B", s.in_paylen_avg);
        }
        let jit = self.jitter_clause();
        let tp = self.throughput_clause();
        out(format!(
            "  {DIM}{}{RESET}  {delay}  ·  {extra}{jit}{tp}\n",
            fmt_hm(ts)
        ));
        if s.drop_with_flat_rtt {
            out(format!(
                "  {YELLOW}!{RESET} {} one-sided loss {:.1}% on opponent's stream, round-trip flat (possible lag switch)\n",
                fmt_hm(ts), s.loss_pct
            ));
        }
        self.p2p_delay_recap_start = ts;
        let elapsed = (ts - self.info.start) / 1_000_000;
        let mut found = crate::p2p_delay::likely_cheats(&self.p2p_delay.report(), elapsed);
        found.extend(self.throughput_signature());
        self.announce_new(ts, &found);
    }

    fn draw_status(&self) {
        if !self.info.active || self.graph.is_empty() {
            return;
        }
        let i = &self.info;
        let last = *self.graph.last().unwrap_or(&0);
        let range = match stats(&self.graph) {
            Some((min, avg, max)) => {
                format!("{DIM}min{RESET} {min} {DIM}avg{RESET} {avg} {DIM}max{RESET} {max}")
            }
            None => String::new(),
        };
        let delay = if i.p2p {
            if self.p2p_delay.have_delay() {
                format!(
                    "  {DIM}input delay{RESET} {} ms",
                    self.p2p_delay.cur_delay_ms()
                )
            } else {
                String::new()
            }
        } else if self.delay.valid() {
            format!("  {DIM}input delay{RESET} {} ms", self.delay.cur_ms())
        } else {
            String::new()
        };
        let packets = match self.packet_rate.current() {
            Some((received, clean)) => {
                format!("  {DIM}game packets/s{RESET} received {received}/{EXPECTED} clean {clean}/{EXPECTED}")
            }
            None => String::new(),
        };
        status_line(&format!(
            "  ping {} {}  {range}  loss {:.1}%{delay}{packets}  {}",
            sparkline(&self.graph),
            fmt_ms(last),
            i.loss,
            fmt_clock((self.now - i.start) / 1_000_000)
        ));
    }

    fn match_end(&mut self) {
        crate::util::keep_status_line();
        if self.recap.len() >= 10 {
            self.print_recap();
        }
        let i = &self.info;
        let elapsed = (self.now - i.start) / 1_000_000;
        self.finished.push(MatchSummary {
            p2p: i.p2p,
            ip: i.ip.clone(),
            port: i.port,
            duration_s: elapsed,
            initial: i.initial,
            samples: i.samples,
            min: i.min,
            avg: i.avg,
            max: i.max,
            max_loss: i.max_loss,
        });
        if elapsed >= 60 {
            let ping = if i.samples > 0 {
                format!("ping avg {} (min {}, max {})", fmt_ms(i.avg), i.min, i.max)
            } else {
                "ping n/a".into()
            };
            let delay = if self.delay.valid() {
                format!(
                    " - input delay — avg {} ms · peak {} ms · {} rises · {} recoveries · update holdup {} ms (match)",
                    self.delay.avg_ms(),
                    self.delay.peak_ms(),
                    self.delay.increases(),
                    self.delay.decreases(),
                    self.holdup.total_ms(),
                )
            } else if i.p2p && self.p2p_delay.have_delay() {
                format!(
                    " - input delay — avg {} ms · peak {} ms · {} rises · {} recoveries · update holdup {} ms (match)",
                    self.p2p_delay.avg_ms(),
                    self.p2p_delay.peak_ms(),
                    self.p2p_delay.increases(),
                    self.p2p_delay.decreases(),
                    self.holdup.total_ms(),
                )
            } else {
                String::new()
            };
            out(format!(
                "  {GREEN}Match over - {} - {ping}{GREEN} - worst loss {:.1}%{delay}{RESET}\n",
                fmt_duration(elapsed),
                i.max_loss
            ));
            // Clock-regulation (sawtooth) summary. Two lines: the evidence, then —
            // only when strictly confirmed — the call-out. The sawtooth is a
            // positive, one-sided, periodic signature that a normal connection or
            // engine resync cannot produce, so unlike the ambiguous signals below
            // it IS named as a confirmed cheat.
            if self.regulator.cycles() > 0 {
                // Mode-aware wording: P2P is a decaying sawtooth on the clock gap;
                // C-S is a banking staircase (ratchet) on the drift level.
                let (shape, unit, floor_lbl, amp_lbl, body) = if i.p2p {
                    (
                        "sawtooth",
                        "cycles",
                        "gap floor",
                        "top-up",
                        "driven back up each time the gap decays toward the setpoint",
                    )
                } else {
                    (
                        "ratchet",
                        "steps",
                        "plateau",
                        "step",
                        "banked up by repeated one-sided upward steps (it recovers between them, \
                         but is driven back up)",
                    )
                };
                let side = if self.regulator.driving_you() {
                    if i.p2p {
                        "your clock"
                    } else {
                        "your input delay"
                    }
                } else if i.p2p {
                    "opponent's clock"
                } else {
                    "server clock"
                };
                out(format!(
                    "  {DIM}Clock regulation (one-sided {shape}): {} {unit} · period ~{}s · \
                     {floor_lbl} ~{} ms · {amp_lbl} ~{} ms · drives {}{RESET}\n",
                    self.regulator.cycles(),
                    self.regulator.period_ms() / 1000,
                    self.regulator.floor_ms(),
                    self.regulator.amp_ms(),
                    side,
                ));
                if self.regulator.confirmed() {
                    out(format!(
                        "  {RED}⚠ CONFIRMED automated network manipulation — one-sided clock-gap \
                         regulation ({shape}).{RESET} The advantage is {body}, {} times on a ~{}s \
                         cycle, one-sided. A normal connection or engine resync moves both clocks \
                         and is irregular; this does not.\n",
                        self.regulator.cycles(),
                        self.regulator.period_ms() / 1000,
                    ));
                }
            }
            {
                let peak_ms = if self.delay.valid() {
                    self.delay.peak_ms()
                } else if i.p2p && self.p2p_delay.have_delay() {
                    self.p2p_delay.peak_ms()
                } else {
                    0
                };
                self.hook(
                    "match_end",
                    self.now,
                    vec![
                        ("duration_s", Val::Int(elapsed)),
                        ("ping_avg", Val::Int(i.avg)),
                        ("ping_min", Val::Int(i.min)),
                        ("ping_max", Val::Int(i.max)),
                        ("loss_pct", Val::Float(i.max_loss as f64)),
                        ("delay_peak_ms", Val::Int(peak_ms)),
                    ],
                );
                let d = self.hooks.dropped();
                if d > 0 {
                    out(format!(
                        "  {DIM}note: {d} hook event(s) dropped - a --hook command could not keep up{RESET}\n"
                    ));
                }
            }
            if self.throughput.have() {
                let whose = if i.p2p { "opponent" } else { "server" };
                out(format!(
                    "  {DIM}Send rate - you {:.2} KB/s avg (floor {:.2}), {whose} {:.2} KB/s avg (floor {:.2}){RESET}\n",
                    self.throughput.out_avg(),
                    self.throughput.out_min(),
                    self.throughput.in_avg(),
                    self.throughput.in_min(),
                ));
            }
            if let Some((received, clean)) = self.packet_rate.average() {
                out(format!(
                    "  {DIM}Game packets per second - received {received:.1}/{EXPECTED} avg, clean {clean:.1}/{EXPECTED} avg (clean = no SLIP, HOLD, duplicate or reorder){RESET}\n",
                ));
            }
            // Observational C-S metric (not a verdict): how fast the relay returned
            // our own inputs. Includes the network round trip.
            if let Some(e) = self.echo.stats().filter(|_| !i.p2p) {
                out(format!(
                    "  {DIM}Input echo ~{} ms ({}-{} ms, {} readings) - time for the server to return your inputs, ping included{RESET}\n",
                    e.median, e.min, e.max, e.readings,
                ));
            }
            // Observational P2P metric (not a verdict): opponent packet size,
            // a frame-packing proxy.
            if i.p2p && self.p2p_delay.in_paylen_avg() > 0 {
                out(format!(
                    "  {DIM}Opponent packet size avg {} B (frame-packing proxy){RESET}\n",
                    self.p2p_delay.in_paylen_avg(),
                ));
            }
            // Engine sync/resync windows (both modes): a tally of the pause-then-
            // catch-up stalls flagged live. Observational.
            if self.sync_events > 0 {
                out(format!(
                    "  {DIM}Sync windows (engine resync): {}{RESET}\n",
                    self.sync_events,
                ));
            }
            // Named signatures for both modes: P2P reads the opponent's own stream;
            // C-S reads only the relay, so the one thing readable there is
            // clock drift. Observational - the player draws the conclusion.
            let mut cheats = if i.p2p {
                crate::p2p_delay::likely_cheats(&self.p2p_delay.report(), elapsed)
            } else {
                self.cs_signatures(elapsed)
            };
            cheats.extend(self.throughput_signature());
            // The regulation call-out above is itself a confirmed manipulation finding,
            // so never follow it with a "looked clean" conclusion — that was the
            // contradiction. Only call the stream clean when nothing fired at all.
            if cheats.is_empty() {
                if !self.regulator.confirmed() {
                    let clean = if i.p2p {
                        "No clear network manipulation this match - the packet stream looked clean. (Receive-side or engine cheats leave no network signature.)"
                    } else {
                        "No large input delay this match. (In client-server you see only the relay, not the opponent, so manipulation on their side can leave no readable trace; receive-side/engine cheats leave none either.)"
                    };
                    out(format!("  {DIM}{clean}{RESET}\n"));
                }
            } else {
                out(format!(
                    "  {BOLD}Network signatures observed this match (you draw the conclusion):{RESET}\n"
                ));
                for (_kind, c) in &cheats {
                    out(format!("    {YELLOW}\u{2022}{RESET} {c}\n"));
                }
                let note = if i.p2p {
                    "A clean connection does not produce this pattern."
                } else {
                    "Your own connection looked clean while this happened; it does not show who or what caused it."
                };
                out(format!("  {DIM}{note}{RESET}\n"));
            }
            if i.p2p {
                // The stream stopping within ~2 s of a disruption looks like the
                // connection was pulled mid-play rather than a natural full-time end.
                // Only noted alongside detected manipulation, to avoid false alarms.
                let cut_during_disruption = !cheats.is_empty()
                    && self
                        .p2p_delay
                        .last_event()
                        .is_some_and(|e| self.last_p2p >= e && self.last_p2p - e <= 2_000_000);
                if cut_during_disruption {
                    out(format!(
                        "    {YELLOW}\u{2022}{RESET} Stream cut moments after a disruption - possible forced disconnect / void attempt (watch for a quick reconnect)\n"
                    ));
                }
            }
            if elapsed > 90 {
                self.log_match(elapsed);
            }
        } else if i.p2p {
            out(format!(
                "  {DIM}Match ended after {} (declined or cancelled){RESET}\n",
                fmt_duration(elapsed)
            ));
        } else {
            out(format!(
                "  {DIM}Match ended after {} (declined, cancelled, or the game switched to TCP){RESET}\n",
                fmt_duration(elapsed)
            ));
        }
        // Remember how this P2P match ended, to spot a quick reconnect next time.
        if self.info.p2p {
            self.last_end_stream_ts = self.last_p2p;
            self.last_end_ip = self.info.ip.clone();
        }
        self.info = MatchInfo {
            print_count: 0,
            ..Default::default()
        };
        self.p2p = P2pStats::default();
        self.psp = PspStats::default();
        self.write_overlay("exit");
        if let Some(o) = &self.overlay {
            o.show(crate::overlay::Status::Waiting);
        }
    }

    fn log_match(&self, elapsed: i64) {
        let Some(path) = &self.cfg.match_log else {
            return;
        };
        let mut text = String::new();
        if !path.exists() {
            text.push_str("MatchTime,IP,Port,Region,MatchMode,Provider,MatchDuration,InitialDelay(ms),MinDelay(ms),AvgDelay(ms),MaxDelay(ms),MaxLossRate,MaxInputDelay(slots),MaxInputDelay(ms)\n");
        }
        text.push_str(&self.csv_row(elapsed));
        text.push('\n');
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(text.as_bytes());
        }
    }

    pub fn csv_row(&self, elapsed: i64) -> String {
        let i = &self.info;
        let (delay_slots, delay_ms) = if self.delay.valid() {
            (
                self.delay.peak_slots().to_string(),
                self.delay.peak_ms().to_string(),
            )
        } else if i.p2p && self.p2p_delay.have_delay() {
            // P2P has no slot concept; report ms only.
            (String::new(), self.p2p_delay.peak_ms().to_string())
        } else {
            (String::new(), String::new())
        };
        format!(
            "{},{},{},{},{},{},{:02}:{:02}:{:02},{},{},{},{},{:.1}%,{},{}",
            fmt_full(i.start),
            i.ip,
            i.port,
            csv_field(&i.area),
            if i.p2p { "peer-peer" } else { "client-server" },
            if i.p2p {
                "-".to_string()
            } else {
                crate::cloud::describe(&i.ip)
            },
            elapsed / 3600,
            elapsed / 60 % 60,
            elapsed % 60,
            i.initial,
            i.min,
            i.avg,
            i.max,
            i.max_loss,
            delay_slots,
            delay_ms
        )
    }

    // ---- 1 Hz worker, split around the blocking probe

    /// Server to probe this tick (client-server matches only).
    pub fn probe_target(&mut self) -> Option<(String, u16)> {
        if !self.info.active {
            self.probe_ticks = 0;
            return None;
        }
        (!self.info.p2p).then(|| (self.info.ip.clone(), self.info.port))
    }

    pub fn after_probe(&mut self, ms: i64) {
        self.probe_ticks += 1;
        if ms < 1000 {
            self.update_match_info(ms, 0.0);
        }
        self.print_sample(ms);
    }

    /// Ends a match still open (end of a replay).
    pub fn finish(&mut self) {
        if self.info.active {
            self.match_end();
        }
        // Drain the hook worker so end-of-match events (match_end, a late
        // regulation call-out) actually run before the process exits.
        self.hooks.shutdown();
    }

    pub fn tick(&mut self, now: Micros) {
        self.now = self.now.max(now);
        let now = self.now;
        if self.info.active && self.probe_ticks % 2 == 0 {
            self.update_overlay();
        }
        let psp_running = self.psp.active;
        self.speed.tick(now, psp_running);
        if self.psp.active && (now - self.last_psp) / 1_000_000 > 8 {
            self.match_end();
        }
        if self.p2p.session_started && (now - self.last_p2p) / 1_000_000 > 3 {
            self.match_end();
        }
    }
}

/// Min, average and max of the answered samples (no-answer samples are 1000 ms or more).
fn stats(samples: &[i64]) -> Option<(i64, i64, i64)> {
    let ok: Vec<i64> = samples.iter().copied().filter(|&ms| ms < 1000).collect();
    let min = *ok.iter().min()?;
    let max = *ok.iter().max()?;
    Some((min, ok.iter().sum::<i64>() / ok.len() as i64, max))
}

/// Quotes a CSV field when needed (locations like `Paris, France` contain commas).
fn csv_field(s: &str) -> String {
    if s.contains([',', '"']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// The overlay event for a delay change: up (climbing) or down (recovered).
fn delay_flash(p2p: bool, delta: i64) -> crate::overlay::Flash {
    use crate::overlay::Flash;
    match (p2p, delta > 0) {
        (true, true) => Flash::DelayUp,
        (true, false) => Flash::DelayDown,
        (false, true) => Flash::DriftUp,
        (false, false) => Flash::DriftDown,
    }
}

/// Whether the round-trip looks flat enough that clock drift is not just the
/// effect of a bad line. Judged by how far the AVERAGE sits above the
/// floor (min) — a single transient spike barely moves the average, unlike max-min,
/// where one outlier (e.g. a 33 ms blip on an otherwise 13-15 ms line) would wrongly
/// disqualify the whole match. Loss must also be low.
fn ping_looks_flat(min: i64, avg: i64, max_loss: f32, samples: i64) -> bool {
    samples > 0 && max_loss < 2.0 && (avg - min) <= (avg / 4).max(8)
}

pub fn is_psp_msg(m: u16) -> bool {
    m & 0xfeff == 0xf088 || m == 0xe660
}

pub fn is_p2p_msg(m: u16) -> bool {
    m == 0 || m & 0xfeff == 0x080b || m & 0xfeff == 0x080c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{eth_ipv4_udp, parse, DLT_EN10MB};

    #[test]
    fn ping_flat_tolerates_a_single_spike() {
        // Live case that caused the false negative: a 13-15 ms line with one 33 ms
        // blip (min 13, avg 14). max-min was 20 and wrongly failed the old gate;
        // avg-min is 1, so it is correctly flat.
        assert!(ping_looks_flat(13, 14, 0.8, 1500));
        // A clean but distant server: flat high ping (min 78, avg 79).
        assert!(ping_looks_flat(78, 79, 0.4, 1500));
        // A genuinely jittery / degrading line: average far above the floor.
        assert!(!ping_looks_flat(20, 60, 0.0, 1500));
        // High loss is never flat, however tight the timing.
        assert!(!ping_looks_flat(13, 14, 5.0, 1500));
        // No samples yet: not flat.
        assert!(!ping_looks_flat(0, 0, 0.0, 0));
    }

    fn mon(tag: &str) -> Monitor {
        let dir = std::env::temp_dir().join(format!("efm-test-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("matchlogs.csv");
        let _ = std::fs::remove_file(&log);
        Monitor::new(
            Config {
                match_log: Some(log),
                ..Default::default()
            },
            vec!["192.168.1.10".into()],
            GeoDb::default(),
            SpeedServers::load(dir.join("speedtest.txt")),
        )
    }

    fn feed(
        m: &mut Monitor,
        src: [u8; 4],
        dst: [u8; 4],
        sp: u16,
        dp: u16,
        payload: &[u8],
        ts: Micros,
    ) {
        let f = eth_ipv4_udp(src, dst, sp, dp, payload);
        m.on_packet(&parse(DLT_EN10MB, &f).unwrap(), ts);
    }

    fn msg(t: u16, len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        v[..2].copy_from_slice(&t.to_be_bytes());
        v
    }

    const ME: [u8; 4] = [192, 168, 1, 10];
    const PEER: [u8; 4] = [81, 2, 3, 4];
    const GCP: [u8; 4] = [34, 84, 43, 65];
    const AWS: [u8; 4] = [15, 188, 178, 40];

    #[test]
    fn message_classes() {
        assert!(is_psp_msg(0xf088) && is_psp_msg(0xf188) && is_psp_msg(0xe660));
        assert!(is_p2p_msg(0) && is_p2p_msg(0x080b) && is_p2p_msg(0x090b) && is_p2p_msg(0x090c));
        assert!(!is_p2p_msg(0xf188) && !is_psp_msg(0x080b));
    }

    #[test]
    fn local_rules() {
        let m = mon("local");
        assert!(m.is_local("192.168.1.10"));
        assert!(m.is_local("10.0.0.5"));
        assert!(m.is_local("172.20.1.1"));
        assert!(!m.is_local("81.2.3.4"));
    }

    #[test]
    fn client_server_latency_and_loss() {
        let mut m = mon("psp");
        feed(&mut m, ME, AWS, 5000, 30123, &msg(0xe660, 20), 1_000_000);
        feed(&mut m, AWS, ME, 30123, 5000, &msg(0xf088, 20), 1_048_000);
        assert!(m.info.active && !m.info.p2p);
        assert_eq!(m.info.ip, "15.188.178.40");
        assert_eq!(m.info.initial, 48);
        assert_eq!(
            crate::cloud::lookup(&m.info.ip).map(|x| x.0),
            Some(crate::cloud::Provider::Aws)
        );
        let mut ts = 2_000_000;
        for g in 1u8..=4 {
            for _ in 0..200 {
                ts += 1000;
                let mut d = msg(0xf188, 20);
                d[9] = g;
                feed(&mut m, AWS, ME, 30123, 5000, &d, ts);
            }
        }
        assert!(
            (m.info.max_loss - 21.875).abs() < 0.01,
            "{}",
            m.info.max_loss
        );
        // > 8 s of silence ends the match
        m.info.start = ts + 9_000_000 - 120_000_000;
        m.tick(ts + 9_000_000);
        assert!(!m.info.active);
        assert_eq!(
            m.finished[0].to_string(),
            "match client-server remote=15.188.178.40:30123 provider=\"AWS eu-west-3\" \
             duration=120s initial=48ms samples=1 min=48ms avg=48ms max=48ms max_loss=21.9%"
        );
        let csv = std::fs::read_to_string(m.cfg.match_log.as_ref().unwrap()).unwrap();
        assert!(
            csv.lines().nth(1).unwrap().contains(
                ",15.188.178.40,30123,\"Paris, France\",client-server,AWS eu-west-3,00:02:00,48,"
            ),
            "{csv}"
        );
    }

    #[test]
    fn recap_every_minute_and_spikes() {
        let mut m = mon("recap");
        m.info.active = true;
        m.info.start = 1_000_000;
        m.now = 1_000_000;
        assert_eq!(stats(&[40, 1000, 20, 30]), Some((20, 30, 40)));
        assert_eq!(stats(&[1000]), None);
        for s in 0..59 {
            m.now = 1_000_000 + s * 1_000_000;
            m.print_sample(if s == 30 { 250 } else { 40 });
            assert_eq!(m.in_spike, s == 30);
        }
        assert_eq!(m.recap.len(), 59);
        m.now += 2_000_000;
        m.print_sample(40);
        assert_eq!(m.recap.len(), 1, "a new period starts after 60 s");
        assert_eq!(m.graph.len(), GRAPH_LEN);
    }

    #[test]
    fn p2p_rtt_by_transaction_id() {
        let mut m = mon("p2p");
        feed(&mut m, ME, PEER, 5000, 6000, &msg(0x080b, 20), 1_000_000);
        assert!(m.info.active && m.info.p2p);
        let mut req = msg(0x080c, 20);
        req[8..20].copy_from_slice(b"ABCDEFGHIJKL");
        let mut rsp = msg(0x090c, 20);
        rsp[8..20].copy_from_slice(b"ABCDEFGHIJKL");
        feed(&mut m, ME, PEER, 5000, 6000, &req, 2_000_000);
        feed(&mut m, PEER, ME, 6000, 5000, &rsp, 2_035_000);
        assert_eq!(m.info.initial, 35);
        rsp[19] = b'X'; // wrong tid ignored
        feed(&mut m, PEER, ME, 6000, 5000, &rsp, 2_090_000);
        assert_eq!(m.info.current, 35);
    }

    #[test]
    fn p2p_session_from_game_data() {
        let mut m = mon("game");
        let mut ts = 1_000_000;
        for g in 0u8..3 {
            for k in 0..200 {
                ts += 1000;
                if k % 5 == 0 {
                    continue; // 20% loss
                }
                let mut d = msg(0, 20);
                d[2] = g;
                feed(&mut m, PEER, ME, 6000, 5000, &d, ts);
            }
        }
        assert!(m.p2p.session_started);
        assert_eq!(m.p2p.major_ip, "81.2.3.4");
        assert!(m.info.max_loss > 30.0, "{}", m.info.max_loss);
        m.tick(ts + 4_000_000);
        assert!(!m.info.active);
    }

    #[test]
    fn speed_test_packets() {
        let mut m = mon("speed");
        feed(&mut m, ME, GCP, 5000, 5521, &[0x12, 0x34], 1_000_000);
        feed(&mut m, GCP, ME, 5521, 5000, &[0x12, 0x34], 1_025_000);
        let s = m
            .speed
            .servers
            .iter()
            .find(|s| s.ip == "34.84.43.65")
            .unwrap();
        assert_eq!((s.requests, s.responses, s.min), (1, 1, 25));
        assert!(!m.info.active);
    }
}
