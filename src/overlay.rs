//! Small always-on-top window showing the current match (`--overlay`, Windows only).
//!
//! It is meant to be readable at a glance on the accept/decline screen: where
//! the match goes and how far it is. The window never takes the focus away
//! from the game, can be dragged with the mouse, and is updated from the
//! monitor through [`Overlay::show`].

use crate::packet_rate::EXPECTED;

/// What the overlay displays.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Waiting,
    Match {
        p2p: bool,
        /// Cloud provider and region (client-server), empty for peer-to-peer.
        provider: String,
        /// Country-Region-City, or the cloud region when unknown.
        area: String,
        /// Opponent/server IP, shown next to the area.
        ip: String,
        /// Opponent/server UDP port, appended to the IP line. 0 hides it.
        port: u16,
        /// Latest latency in ms (initial latency until the first sample).
        latency: i64,
        loss: f32,
        /// Experimental, in ms; `None` when not available. Input delay in P2P,
        /// clock drift in C-S (see `delay_label`).
        delay_ms: Option<i64>,
        /// Accumulated lag this match in ms; `None` when not tracked yet.
        lag_ms: Option<i64>,
        /// Game packets in the last full second: received and clean. `None`
        /// until one has passed.
        packets: Option<(u32, u32)>,
        /// Live send rate of the stream you receive (opponent in P2P, relay in
        /// C-S) and of your own uploads, in KB/s. 0 until the first second.
        kbps_in: f32,
        kbps_out: f32,
        /// Observational P2P metric: smoothed opponent packet size (bytes),
        /// a frame-packing proxy. 0 in C-S or until measured.
        opp_pkt_b: u32,
        /// Your and the other side's (server in C-S, opponent in P2P) send-clock
        /// slip in ms, shown side by side. `None` before they are measured.
        clk_cli_ms: Option<i64>,
        clk_srv_ms: Option<i64>,
        /// Clock-regulation (sawtooth) cycles counted so far, and their median
        /// period in ms. The live indicator appears once a few have accrued.
        reg_cycles: u32,
        reg_period_ms: i64,
    },
}

/// Build version, shown dimly in a corner of the overlay.
#[cfg_attr(not(windows), allow(dead_code))]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A transient event shown as a fading text notification in the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flash {
    /// Inbound stream stalled (>70 ms gap).
    Hold,
    /// Our client reports it is not receiving the opponent's frames.
    Starve,
    /// Input-delay spike well above the match baseline.
    Spike,
    /// Catch-up burst immediately after a stall.
    Bunch,
    /// A sequence number arrived out of order (late/reordered packet).
    Reorder,
    /// A duplicate sequence number arrived.
    Dup,
    /// Input delay stepped up (the live "delay is climbing" event).
    DelayUp,
    /// Input delay stepped down (recovered).
    DelayDown,
    /// Client-server: the two clocks moved further apart.
    DriftUp,
    /// Client-server: the two clocks moved back together.
    DriftDown,
    /// Engine sync/resync window: the stream paused then caught up in a burst.
    Sync,
    /// Network-manipulation instance: one one-sided clock-gap injection cycle.
    Manip,
    /// The clock gap (you − opp/server) widened by a step.
    GapUp,
    /// The clock gap narrowed by a step (recovered toward even).
    GapDown,
    /// A packet whose sequence stalled or jumped relative to the clock (the opponent
    /// held frames then released them) — the per-packet gap-steering signature.
    Slip,
}

impl Flash {
    /// Text color as 0xRRGGBB.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn rgb(self) -> u32 {
        match self {
            Flash::Hold => 0xfacc15,                         // yellow
            Flash::Starve => 0xfb923c,                       // orange
            Flash::Spike => 0xf87171,                        // red
            Flash::Bunch => 0x60a5fa,                        // blue
            Flash::Reorder => 0xc084fc,                      // purple
            Flash::Dup => 0x34d399,                          // green
            Flash::DelayUp | Flash::DriftUp => 0xf87171,     // red
            Flash::DelayDown | Flash::DriftDown => 0x4ade80, // green
            Flash::Sync => 0x22d3ee,                         // cyan
            Flash::Manip => 0xf87171,                        // red (same as the indicator)
            Flash::GapUp => 0xf59e0b,                        // amber (gap widening)
            Flash::GapDown => 0x4ade80,                      // green (gap recovering)
            Flash::Slip => 0xe879f9,                         // magenta (seq-vs-clock slip)
        }
    }

    /// Short label shown in the notification strip.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn label(self) -> &'static str {
        match self {
            Flash::Hold => "HOLD",
            Flash::Starve => "STARVE",
            Flash::Spike => "SPIKE",
            Flash::Bunch => "BURST",
            Flash::Reorder => "REORDER",
            Flash::Dup => "DUP",
            Flash::DelayUp => "DELAY \u{2191}",
            Flash::DelayDown => "DELAY \u{2193}",
            Flash::DriftUp => "DRIFT \u{2191}",
            Flash::DriftDown => "DRIFT \u{2193}",
            Flash::Sync => "SYNC",
            Flash::Manip => "MANIP",
            Flash::GapUp => "GAP \u{2191}",
            Flash::GapDown => "GAP \u{2193}",
            Flash::Slip => "SLIP",
        }
    }
}

/// What the delay reading is called in each mode. In P2P it is a measured round
/// trip; in C-S it is only how far the server's clock and ours moved apart.
pub fn delay_label(_p2p: bool) -> &'static str {
    // User-facing label is "input delay" in both modes (consistent, and it matches
    // what the player feels). In client-server the underlying quantity is the
    // server's send-clock drift (see crate::delay / docs); that stays the mechanism.
    "input delay"
}

/// Show the live clock-regulation indicator once this many cycles have accrued.
const REG_LIVE_MIN: u32 = 3;

/// Text lines shown by the window (also used by tests). The fifth line is the
/// side-by-side clocks, plus the live regulation indicator when present.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn lines(s: &Status) -> [String; 7] {
    match s {
        Status::Waiting => [
            "efootball-monitor".into(),
            "Waiting for a match...".into(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ],
        Status::Match {
            p2p,
            provider,
            area,
            ip,
            port,
            latency,
            loss,
            delay_ms,
            lag_ms,
            packets,
            kbps_in,
            kbps_out,
            opp_pkt_b,
            clk_cli_ms,
            clk_srv_ms,
            reg_cycles,
            reg_period_ms,
        } => {
            let head = if *p2p {
                "PEER-TO-PEER".to_string()
            } else if provider.is_empty() {
                "CLIENT-SERVER".to_string()
            } else {
                format!("CLIENT-SERVER  ·  {provider}")
            };
            let lat = if *latency > 0 {
                format!("ping {latency} ms")
            } else {
                "ping -- ms".into()
            };
            let whose = if *p2p { "Opponent" } else { "Server" };
            let who = if area.is_empty() {
                whose.to_string()
            } else {
                format!("{whose}: {area}")
            };
            // The opponent/server IP:port sits on its own line (empty when hidden).
            let ipline = if ip.is_empty() {
                String::new()
            } else if *port > 0 {
                format!("{ip}:{port}")
            } else {
                ip.clone()
            };
            // The current delay or drift is always shown (a permanent readout);
            // "-- ms" until the first measurement is available.
            let d = match delay_ms {
                Some(ms) => format!("{ms} ms"),
                None => "-- ms".to_string(),
            };
            // Update holdup is always shown (a permanent readout like input delay),
            // reading 0 ms when the inbound stream has no accumulated dead air.
            let hold = lag_ms.unwrap_or(0);
            let stats = format!(
                "{lat}   {loss:.1}% loss   {} {d}   update holdup {hold} ms",
                delay_label(*p2p)
            );
            // Send rates moved to the chart legend (down/up with live values), so
            // the stats line stays short enough not to clip. Opponent packet size
            // is still reported in the terminal recap/summary, not the overlay.
            let _ = (kbps_in, kbps_out, opp_pkt_b);
            // Side-by-side send clocks, shown the same way in both modes: each side's
            // *current* deviation from its own steady rate (a live movement gauge), so
            // both read near 0 in calm play and spike only while that clock is moving.
            // Client-server compares you against the relay's clock ("server"); P2P
            // compares you against the opponent's clock ("opp"). "+N" so the sign shows.
            let clocks = match (clk_cli_ms, clk_srv_ms) {
                (Some(c), Some(s)) => {
                    let other = if *p2p { "opp" } else { "server" };
                    // "total" is the net gap between the two clocks (you − other):
                    // the one-sided lead/lag the motion gauges net out to.
                    let total = c - s;
                    format!("clocks   you {c:+} ms    {other} {s:+} ms   (total: {total:+} ms)")
                }
                _ => String::new(),
            };
            // Live network-manipulation indicator: its own line (readable), once a
            // few one-sided sawtooth/ratchet cycles have accrued. "instances" = the
            // injection cycles counted; "~Ts intervals" = their cadence.
            let manip = if *reg_cycles >= REG_LIVE_MIN {
                format!(
                    "⚠ NETWORK MANIPULATION: {reg_cycles} instances, ~{}s intervals",
                    reg_period_ms / 1000
                )
            } else {
                String::new()
            };
            let rate = match packets {
                Some((received, clean)) => {
                    format!("game packets/s   received {received}/{EXPECTED}   clean {clean}/{EXPECTED}")
                }
                None => format!("game packets/s   received --/{EXPECTED}   clean --/{EXPECTED}"),
            };
            [head, who, ipline, stats, clocks, manip, rate]
        }
    }
}

/// Latency color as 0xRRGGBB: green, yellow, orange, red.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn latency_rgb(ms: i64) -> u32 {
    match ms {
        i64::MIN..=0 => 0xb0b0b0,
        1..=59 => 0x4ade80,
        60..=99 => 0xfacc15,
        100..=149 => 0xfb923c,
        _ => 0xf87171,
    }
}

pub struct Overlay {
    #[cfg(windows)]
    _private: (),
}

impl Overlay {
    /// Opens the window on its own thread. Returns `None` where unsupported.
    pub fn start() -> Option<Overlay> {
        #[cfg(windows)]
        {
            win::start();
            Some(Overlay { _private: () })
        }
        #[cfg(not(windows))]
        {
            crate::util::out("The overlay window is only available on Windows.\n");
            None
        }
    }

    pub fn show(&self, status: Status) {
        #[cfg(windows)]
        win::update(status);
        #[cfg(not(windows))]
        let _ = status;
    }

    /// Light a transient event dot in the overlay (no-op off Windows).
    pub fn flash(&self, kind: Flash) {
        #[cfg(windows)]
        win::flash(kind);
        #[cfg(not(windows))]
        let _ = kind;
    }
}

#[cfg(windows)]
mod win {
    use super::{latency_rgb, lines, Flash, Status, VERSION};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::Mutex;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WIDTH: i32 = 560;
    const HEIGHT: i32 = 300;
    const WM_STATUS: u32 = WM_APP + 1;
    /// How long an event notification stays up before it fades out (ms).
    const FADE_MS: u128 = 2600;
    /// Send-rate chart geometry and history length (one sample per second).
    /// CHART_L leaves a left gutter for the speed (KB/s) axis labels; the row
    /// below CHART_BOT holds the time axis labels. CHART_TOP sits below the
    /// text block (header, name, IP, stats, clocks, manipulation line) and its
    /// legend row (CHART_TOP-18).
    const CHART_TOP: i32 = 196;
    const CHART_BOT: i32 = 258;
    const CHART_L: i32 = 44;
    const CHART_R: i32 = WIDTH - 16;
    const CHART_MAX: usize = 240; // ~4 min of 1 Hz samples
    const DOWN_RGB: u32 = 0x60a5fa; // blue, matches the download arrow
    const UP_RGB: u32 = 0x34d399; // green, matches the upload arrow
    const DOWN_FILL: u32 = 0x173049; // dim blue area under the download line
    const GRID_RGB: u32 = 0x1f2a3a; // faint gridlines

    static HWND_: AtomicIsize = AtomicIsize::new(0);
    static STATUS: Mutex<Option<Status>> = Mutex::new(None);
    static EVENTS: Mutex<Vec<(Instant, Flash)>> = Mutex::new(Vec::new());
    static HAD_EVENTS: AtomicBool = AtomicBool::new(false);
    /// Per-second (down, up) KB/s history for the chart, and the sampling clock
    /// plus the match key that owns it (cleared when the match changes).
    static HIST: Mutex<Vec<(f32, f32)>> = Mutex::new(Vec::new());
    static LAST_SAMPLE: Mutex<Option<Instant>> = Mutex::new(None);
    static HIST_KEY: Mutex<String> = Mutex::new(String::new());

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// 0xRRGGBB → COLORREF (0x00BBGGRR).
    fn colorref(rgb: u32) -> u32 {
        ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff)
    }

    /// Mix `fg` toward `bg` by `t` (0 = fg, 1 = bg); both 0xRRGGBB.
    fn blend(fg: u32, bg: u32, t: f32) -> u32 {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u32, b: u32| ((a as f32 * (1.0 - t) + b as f32 * t) as u32) & 0xff;
        let r = mix((fg >> 16) & 0xff, (bg >> 16) & 0xff);
        let g = mix((fg >> 8) & 0xff, (bg >> 8) & 0xff);
        let b = mix(fg & 0xff, bg & 0xff);
        (r << 16) | (g << 8) | b
    }

    /// Record a transient event; the paint timer makes it pop and fade.
    pub fn flash(kind: Flash) {
        let mut ev = EVENTS.lock().unwrap();
        ev.push((Instant::now(), kind));
        let n = ev.len();
        if n > 64 {
            ev.drain(0..n - 64);
        }
    }

    pub fn update(status: Status) {
        crate::util::trace("overlay/update: sample_chart + PostMessage");
        sample_chart(&status);
        let mut cur = STATUS.lock().unwrap();
        if cur.as_ref() == Some(&status) {
            return;
        }
        *cur = Some(status);
        drop(cur);
        let hwnd = HWND_.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: posting to a window owned by another thread is allowed.
            unsafe { PostMessageW(hwnd as HWND, WM_STATUS, 0, 0) };
        }
    }

    /// Append a (down, up) KB/s point ~once a second while a match is live, and
    /// reset the history when the match (or mode/opponent) changes.
    fn sample_chart(status: &Status) {
        let Status::Match {
            p2p,
            area,
            ip,
            kbps_in,
            kbps_out,
            ..
        } = status
        else {
            // Between matches: drop the history so the next match starts clean.
            HIST.lock().unwrap().clear();
            *LAST_SAMPLE.lock().unwrap() = None;
            HIST_KEY.lock().unwrap().clear();
            return;
        };
        let key = format!("{p2p}|{area}|{ip}");
        let mut hist = HIST.lock().unwrap();
        let mut last = LAST_SAMPLE.lock().unwrap();
        let mut hkey = HIST_KEY.lock().unwrap();
        if *hkey != key {
            hist.clear();
            *last = None;
            *hkey = key;
        }
        let now = Instant::now();
        let due = last.is_none_or(|t| now.duration_since(t).as_millis() >= 1000);
        if due && (*kbps_in > 0.0 || *kbps_out > 0.0 || !hist.is_empty()) {
            hist.push((*kbps_in, *kbps_out));
            let n = hist.len();
            if n > CHART_MAX {
                hist.drain(0..n - CHART_MAX);
            }
            *last = Some(now);
        }
    }

    pub fn start() {
        STATUS.lock().unwrap().get_or_insert(Status::Waiting);
        std::thread::spawn(|| {
            // SAFETY: plain Win32 window creation and message loop, all on this thread.
            unsafe { run() }
        });
    }

    unsafe fn run() {
        let class = wide("EfmOverlay");
        let hinst = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: 0 as _,
            hCursor: LoadCursorW(0 as _, IDC_SIZEALL),
            hbrBackground: 0 as _,
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let title = wide("efootball-monitor");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            screen_w - WIDTH - 24,
            24,
            WIDTH,
            HEIGHT,
            0 as _,
            0 as _,
            hinst,
            std::ptr::null(),
        );
        if hwnd == 0 as _ {
            crate::util::out("Could not open the overlay window.\n");
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, 230, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        HWND_.store(hwnd as isize, Ordering::Release);
        // ~20 fps timer so event dots can drift and fade between status changes.
        SetTimer(hwnd, 1, 50, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, 0 as _, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        HWND_.store(0, Ordering::Release);
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            // Drag the window from anywhere.
            WM_NCHITTEST => HTCAPTION as LRESULT,
            // Never steal the focus from the game.
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            // Right click hides the window until the next match.
            WM_NCRBUTTONUP => {
                ShowWindow(hwnd, SW_HIDE);
                0
            }
            WM_STATUS => {
                crate::util::trace("overlay/wnd_proc: WM_STATUS");
                if matches!(*STATUS.lock().unwrap(), Some(Status::Match { .. })) {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                InvalidateRect(hwnd, std::ptr::null(), 1);
                0
            }
            WM_TIMER => {
                crate::util::trace("overlay/wnd_proc: WM_TIMER");
                // Drop faded events; repaint while any (or one) is still alight.
                let now = Instant::now();
                let mut ev = EVENTS.lock().unwrap();
                ev.retain(|(t, _)| now.duration_since(*t).as_millis() < FADE_MS);
                let any = !ev.is_empty();
                drop(ev);
                if any || HAD_EVENTS.swap(any, Ordering::Relaxed) {
                    InvalidateRect(hwnd, std::ptr::null(), 1);
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                crate::util::trace("overlay/wnd_proc: WM_PAINT -> paint()");
                paint(hwnd);
                crate::util::trace("overlay/wnd_proc: WM_PAINT paint() returned");
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }

    unsafe fn font(height: i32, weight: i32) -> HFONT {
        let face = wide("Segoe UI");
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as _,
            OUT_DEFAULT_PRECIS as _,
            CLIP_DEFAULT_PRECIS as _,
            CLEARTYPE_QUALITY as _,
            (DEFAULT_PITCH | FF_DONTCARE) as _,
            face.as_ptr(),
        )
    }

    unsafe fn text(hdc: HDC, x: i32, y: i32, s: &str, f: HFONT, rgb: u32) {
        let w: Vec<u16> = s.encode_utf16().collect();
        let old = SelectObject(hdc, f as _);
        SetTextColor(hdc, colorref(rgb));
        TextOutW(hdc, x, y, w.as_ptr(), w.len() as i32);
        SelectObject(hdc, old);
    }

    /// Pixel width of `s` in font `f` — used to place one run right after another.
    unsafe fn text_w(hdc: HDC, s: &str, f: HFONT) -> i32 {
        let w: Vec<u16> = s.encode_utf16().collect();
        let old = SelectObject(hdc, f as _);
        let mut sz = SIZE { cx: 0, cy: 0 };
        let _ = GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32, &mut sz);
        SelectObject(hdc, old);
        sz.cx
    }

    /// Draw the send-rate sparkline: download (blue) and upload (green) KB/s over
    /// the recent history, auto-scaled, with the peak value and a small legend.
    /// A "nice" axis ceiling and tick step for a data max, aiming for ~5 ticks
    /// with round (1/2/5 × 10^n) steps so the grid labels read cleanly.
    fn nice_axis(max: f32) -> (f32, f32) {
        let m = max.max(1.0);
        let raw = m / 5.0;
        let pow = 10f32.powf(raw.log10().floor());
        let n = raw / pow;
        let step = if n <= 1.0 {
            1.0
        } else if n <= 2.0 {
            2.0
        } else if n <= 5.0 {
            5.0
        } else {
            10.0
        } * pow;
        ((m / step).ceil() * step, step)
    }

    // Small filled color chip for the legend.
    unsafe fn swatch(hdc: HDC, x: i32, y: i32, col: u32) {
        let r = RECT {
            left: x,
            top: y,
            right: x + 11,
            bottom: y + 9,
        };
        let b = CreateSolidBrush(colorref(col));
        FillRect(hdc, &r, b);
        DeleteObject(b as _);
    }

    unsafe fn draw_chart(hdc: HDC) {
        crate::util::trace("overlay/draw_chart: start");
        let hist = HIST.lock().unwrap();
        let panel = RECT {
            left: CHART_L - 4,
            top: CHART_TOP - 2,
            right: CHART_R + 4,
            bottom: CHART_BOT + 2,
        };
        let pbg = CreateSolidBrush(colorref(0x0b1220));
        FillRect(hdc, &panel, pbg);
        DeleteObject(pbg as _);

        let (cur_d, cur_u) = hist.last().copied().unwrap_or((0.0, 0.0));
        let w = (CHART_R - CHART_L) as f32;
        let h = (CHART_BOT - CHART_TOP) as f32;

        // Legend: colored arrows + live values, with the unit. Blue down-arrow
        // keys the filled band; green up-arrow keys the line.
        let leg = font(14, FW_SEMIBOLD as i32);
        swatch(hdc, CHART_R - 168, CHART_TOP - 15, DOWN_RGB);
        text(
            hdc,
            CHART_R - 153,
            CHART_TOP - 18,
            &format!("\u{2193}{cur_d:.2}"),
            leg,
            DOWN_RGB,
        );
        swatch(hdc, CHART_R - 104, CHART_TOP - 15, UP_RGB);
        text(
            hdc,
            CHART_R - 89,
            CHART_TOP - 18,
            &format!("\u{2191}{cur_u:.2}"),
            leg,
            UP_RGB,
        );
        text(hdc, CHART_R - 34, CHART_TOP - 18, "KB/s", leg, 0x9ca3af);
        DeleteObject(leg as _);

        if hist.len() < 2 {
            let f = font(13, FW_NORMAL as i32);
            text(hdc, CHART_L, CHART_TOP + 24, "collecting…", f, 0x6b7280);
            DeleteObject(f as _);
            return;
        }
        let n = hist.len();

        // Speed axis (y): nice scale so data aligns to labeled gridlines.
        let dmax = hist.iter().map(|&(a, b)| a.max(b)).fold(0.0f32, f32::max);
        let (ymax, ystep) = nice_axis(dmax);
        let point = |i: usize, v: f32| POINT {
            x: CHART_L + (i as f32 / (n - 1) as f32 * w) as i32,
            y: CHART_BOT - ((v / ymax).clamp(0.0, 1.0) * h) as i32,
        };

        // Download = filled band (its translucent shadow); a light-blue edge line
        // is drawn over it below, with the light-green upload line on top.
        let mut area: Vec<POINT> = Vec::with_capacity(n + 2);
        area.push(POINT {
            x: CHART_L,
            y: CHART_BOT,
        });
        for (i, &(d, _)) in hist.iter().enumerate() {
            area.push(point(i, d));
        }
        area.push(POINT {
            x: CHART_R,
            y: CHART_BOT,
        });
        let fill = CreateSolidBrush(colorref(DOWN_FILL));
        let nopen = GetStockObject(NULL_PEN as _);
        let ob = SelectObject(hdc, fill as _);
        let op = SelectObject(hdc, nopen);
        Polygon(hdc, area.as_ptr(), area.len() as i32);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        DeleteObject(fill as _);

        // Grid + axis labels, drawn over the fill so they stay visible.
        let axfont = font(11, FW_NORMAL as i32);
        let grid = CreatePen(PS_SOLID as _, 1, colorref(GRID_RGB));
        let og = SelectObject(hdc, grid as _);
        // Horizontal gridlines + speed (KB/s) labels in the left gutter.
        crate::util::trace("overlay/draw_chart: y-axis gridline loop");
        let mut v = 0.0f32;
        while v <= ymax + 0.001 {
            let y = CHART_BOT - ((v / ymax) * h) as i32;
            MoveToEx(hdc, CHART_L, y, std::ptr::null_mut());
            LineTo(hdc, CHART_R, y);
            let lbl = if ystep < 1.0 {
                format!("{v:.1}")
            } else {
                format!("{v:.0}")
            };
            text(
                hdc,
                CHART_L - 7 - lbl.len() as i32 * 6,
                y - 7,
                &lbl,
                axfont,
                0x6b7280,
            );
            v += ystep;
        }
        crate::util::trace("overlay/draw_chart: time-axis gridline loop");
        // Vertical gridlines + time labels, every 60 s back from "now" (right).
        let mut age = 0i64;
        while (age as usize) < n {
            let idx = (n - 1) as i64 - age;
            let x = CHART_L + (idx as f32 / (n - 1) as f32 * w) as i32;
            MoveToEx(hdc, x, CHART_TOP, std::ptr::null_mut());
            LineTo(hdc, x, CHART_BOT);
            let lbl = if age == 0 {
                "now".to_string()
            } else {
                format!("-{}m", age / 60)
            };
            let lw = lbl.len() as i32 * 6;
            text(
                hdc,
                (x - lw / 2).max(CHART_L),
                CHART_BOT + 3,
                &lbl,
                axfont,
                0x6b7280,
            );
            age += 60;
        }
        SelectObject(hdc, og);
        DeleteObject(grid as _);
        DeleteObject(axfont as _);

        // Download edge (light blue) over its own translucent band, then upload
        // (light green) on top — both drawn over the band and grid.
        crate::util::trace("overlay/draw_chart: data line loop");
        for (up, col) in [(false, DOWN_RGB), (true, UP_RGB)] {
            let pts: Vec<POINT> = hist
                .iter()
                .enumerate()
                .map(|(i, &(d, u))| point(i, if up { u } else { d }))
                .collect();
            let pen = CreatePen(PS_SOLID as _, 2, colorref(col));
            let old = SelectObject(hdc, pen as _);
            Polyline(hdc, pts.as_ptr(), pts.len() as i32);
            SelectObject(hdc, old);
            DeleteObject(pen as _);
        }
        crate::util::trace("overlay/draw_chart: end");
    }

    unsafe fn paint(hwnd: HWND) {
        let status = STATUS.lock().unwrap().clone().unwrap_or(Status::Waiting);
        crate::util::trace("overlay/paint: start");
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let rect = RECT {
            left: 0,
            top: 0,
            right: WIDTH,
            bottom: HEIGHT,
        };
        let bg = CreateSolidBrush(colorref(0x111827));
        FillRect(hdc, &rect, bg);
        DeleteObject(bg as _);

        let (accent, latency) = match &status {
            Status::Match { latency, .. } => (latency_rgb(*latency), *latency),
            Status::Waiting => (0x4b5563, 0),
        };
        let bar = CreateSolidBrush(colorref(accent));
        let left = RECT {
            left: 0,
            top: 0,
            right: 6,
            bottom: HEIGHT,
        };
        FillRect(hdc, &left, bar);
        DeleteObject(bar as _);

        SetBkMode(hdc, TRANSPARENT as _);
        let small = font(16, FW_SEMIBOLD as i32);
        let big = font(26, FW_BOLD as i32);
        let [head, area, ip, stats, clocks, manip, rate] = lines(&status);
        // Each readout on its own row, top to bottom, sized so nothing overlaps or
        // clips in either mode: header, name (large), IP, stats, clocks, game packets,
        // then the network-manipulation line. The send-rate chart sits below.
        text(hdc, 18, 10, &head, small, 0x9ca3af);
        text(hdc, 18, 32, &area, big, 0xf9fafb);
        if !ip.is_empty() {
            text(hdc, 18, 70, &ip, small, 0x9ca3af);
        }
        if !stats.is_empty() {
            let c = if latency > 0 { accent } else { 0x9ca3af };
            text(hdc, 18, 96, &stats, small, c);
        }
        DeleteObject(small as _);
        DeleteObject(big as _);

        // Side-by-side send clocks: dim line on the left, clear of the chart legend.
        if !clocks.is_empty() {
            let cf = font(13, FW_NORMAL as i32);
            text(hdc, 18, 122, &clocks, cf, 0x9ca3af);
            DeleteObject(cf as _);
        }

        // Game packets received per second, below the clocks.
        if !rate.is_empty() {
            let pf = font(16, FW_SEMIBOLD as i32);
            text(hdc, 18, 140, &rate, pf, 0xf9fafb);
            DeleteObject(pf as _);
        }

        // Network-manipulation indicator on its own line, readable: red, semibold.
        if !manip.is_empty() {
            let rf = font(15, FW_SEMIBOLD as i32);
            text(hdc, 18, 160, &manip, rf, 0xf87171);
            DeleteObject(rf as _);
        }

        // Version, dim, bottom-right — clear of long provider headers up top and of
        // the event flashes on the bottom-left.
        let tiny = font(12, FW_NORMAL as i32);
        let vs = format!("v{VERSION}");
        let vw = text_w(hdc, &vs, tiny);
        text(hdc, WIDTH - vw - 12, HEIGHT - 20, &vs, tiny, 0x6b7280);
        DeleteObject(tiny as _);

        // Send-rate sparkline (download + upload KB/s over recent history).
        if matches!(status, Status::Match { .. }) {
            crate::util::trace("overlay/paint: draw_chart");
            draw_chart(hdc);
            crate::util::trace("overlay/paint: draw_chart done");
        }

        // Event notifications: each event appears as a text label (HOLD / STARVE
        // / SPIKE / BURST) and fades out over FADE_MS. Newest on the left, older
        // ones trailing to the right until they disappear.
        let ev = EVENTS.lock().unwrap().clone();
        if !ev.is_empty() {
            let now = Instant::now();
            let nfont = font(14, FW_SEMIBOLD as i32);
            let y = HEIGHT - 22;
            let mut x = 18i32;
            for (t, kind) in ev.iter().rev() {
                let age = now.duration_since(*t).as_millis() as f32 / FADE_MS as f32;
                if age >= 1.0 {
                    continue;
                }
                let col = blend(kind.rgb(), 0x111827, age * 0.85);
                let label = kind.label();
                text(hdc, x, y, label, nfont, col);
                x += label.len() as i32 * 9 + 16;
                if x > WIDTH - 150 {
                    break;
                }
            }
            DeleteObject(nfont as _);
        }
        crate::util::trace("overlay/paint: end (EndPaint)");
        EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_lines() {
        let s = Status::Match {
            p2p: false,
            provider: "Google Cloud asia-northeast1".into(),
            area: "Tokyo, Japan".into(),
            ip: String::new(),
            port: 0,
            latency: 182,
            loss: 2.5,
            delay_ms: None,
            lag_ms: None,
            packets: None,
            kbps_in: 0.0,
            kbps_out: 0.0,
            opp_pkt_b: 0,
            clk_cli_ms: None,
            clk_srv_ms: None,
            reg_cycles: 0,
            reg_period_ms: 0,
        };
        assert_eq!(
            lines(&s),
            [
                "CLIENT-SERVER  ·  Google Cloud asia-northeast1".to_string(),
                "Server: Tokyo, Japan".to_string(),
                String::new(),
                "ping 182 ms   2.5% loss   input delay -- ms   update holdup 0 ms".to_string(),
                String::new(),
                String::new(),
                "game packets/s   received --/54   clean --/54".to_string(),
            ]
        );
        assert_eq!(latency_rgb(182), 0xf87171);
        assert_eq!(latency_rgb(35), 0x4ade80);
    }

    #[test]
    fn match_lines_with_clock_drift() {
        let s = Status::Match {
            p2p: false,
            provider: String::new(),
            area: "Tokyo, Japan".into(),
            ip: String::new(),
            port: 0,
            latency: 42,
            loss: 0.0,
            delay_ms: Some(519),
            lag_ms: None,
            packets: None,
            kbps_in: 0.0,
            kbps_out: 0.0,
            opp_pkt_b: 0,
            clk_cli_ms: None,
            clk_srv_ms: None,
            reg_cycles: 0,
            reg_period_ms: 0,
        };
        assert_eq!(
            lines(&s)[3],
            "ping 42 ms   0.0% loss   input delay 519 ms   update holdup 0 ms".to_string()
        );
    }

    #[test]
    fn match_lines_p2p_shows_ip_and_lag() {
        let s = Status::Match {
            p2p: true,
            provider: String::new(),
            area: "USA-Texas-Dallas".into(),
            ip: "135.135.200.206".into(),
            port: 32997,
            latency: 60,
            loss: 0.0,
            delay_ms: Some(92),
            lag_ms: Some(16200),
            packets: None,
            kbps_in: 0.0,
            kbps_out: 0.0,
            opp_pkt_b: 0,
            clk_cli_ms: None,
            clk_srv_ms: None,
            reg_cycles: 0,
            reg_period_ms: 0,
        };
        let l = lines(&s);
        assert_eq!(l[0], "PEER-TO-PEER");
        assert_eq!(l[1], "Opponent: USA-Texas-Dallas");
        assert_eq!(l[2], "135.135.200.206:32997");
        assert_eq!(
            l[3],
            "ping 60 ms   0.0% loss   input delay 92 ms   update holdup 16200 ms"
        );
        // No clocks line when the P2P phases haven't settled yet.
        assert_eq!(l[4], "");
    }

    #[test]
    fn match_lines_p2p_shows_clocks_like_client_server() {
        let s = Status::Match {
            p2p: true,
            provider: String::new(),
            area: "USA-Texas-Dallas".into(),
            ip: "135.135.200.206".into(),
            port: 32997,
            latency: 60,
            loss: 0.0,
            delay_ms: Some(92),
            lag_ms: None,
            packets: None,
            kbps_in: 0.0,
            kbps_out: 0.0,
            opp_pkt_b: 0,
            clk_cli_ms: Some(2022),
            clk_srv_ms: Some(1898),
            reg_cycles: 0,
            reg_period_ms: 0,
        };
        // Same clocks line as client-server, but labelled "opp" instead of "server".
        assert_eq!(
            lines(&s)[4],
            "clocks   you +2022 ms    opp +1898 ms   (total: +124 ms)"
        );
        // No regulation indicator until enough cycles accrue.
        assert_eq!(lines(&s)[5], "");
    }

    #[test]
    fn regulation_indicator_is_its_own_line() {
        let s = Status::Match {
            p2p: true,
            provider: String::new(),
            area: "USA-Georgia-Atlanta".into(),
            ip: "73.184.157.86".into(),
            port: 23005,
            latency: 61,
            loss: 0.0,
            delay_ms: Some(62),
            lag_ms: None,
            packets: None,
            kbps_in: 0.0,
            kbps_out: 0.0,
            opp_pkt_b: 0,
            clk_cli_ms: Some(-170),
            clk_srv_ms: Some(3),
            reg_cycles: 8,
            reg_period_ms: 31_000,
        };
        let l = lines(&s);
        // Clocks stay clean; the regulation indicator is on its own line (readable).
        assert_eq!(l[4], "clocks   you -170 ms    opp +3 ms   (total: -173 ms)");
        assert_eq!(l[5], "⚠ NETWORK MANIPULATION: 8 instances, ~31s intervals");
    }

    #[test]
    fn match_lines_keep_throughput_off_stats_line() {
        // Send rates render in the chart legend, not the text stats line; opponent
        // packet size is reported in the terminal recap/summary, not the overlay.
        // Neither appears here, keeping the line short enough not to clip.
        let s = Status::Match {
            p2p: true,
            provider: String::new(),
            area: String::new(),
            ip: String::new(),
            port: 0,
            latency: 24,
            loss: 0.0,
            delay_ms: Some(24),
            lag_ms: None,
            packets: None,
            kbps_in: 9.0,
            kbps_out: 11.0,
            opp_pkt_b: 104,
            clk_cli_ms: None,
            clk_srv_ms: None,
            reg_cycles: 0,
            reg_period_ms: 0,
        };
        let stats = &lines(&s)[3];
        assert!(
            !stats.contains("KB/s"),
            "throughput must not be on the stats line: {stats}"
        );
        assert!(
            !stats.contains("opp"),
            "opponent packet size must not be on the overlay stats line: {stats}"
        );
        assert_eq!(
            stats,
            "ping 24 ms   0.0% loss   input delay 24 ms   update holdup 0 ms"
        );
    }

    #[test]
    fn flash_labels() {
        assert_eq!(Flash::Hold.label(), "HOLD");
        assert_eq!(Flash::Starve.label(), "STARVE");
        assert_eq!(Flash::Spike.label(), "SPIKE");
        assert_eq!(Flash::Bunch.label(), "BURST");
        assert_eq!(Flash::DelayUp.label(), "DELAY \u{2191}");
        assert_eq!(Flash::DelayDown.label(), "DELAY \u{2193}");
        assert_eq!(Flash::DriftUp.label(), "DRIFT \u{2191}");
        assert_eq!(Flash::DriftDown.label(), "DRIFT \u{2193}");
    }

    // ---- consistency tests: the indicators must agree across the overlay ----

    fn match_status(p2p: bool, clk_cli: i64, clk_srv: i64) -> Status {
        Status::Match {
            p2p,
            provider: String::new(),
            area: String::new(),
            ip: String::new(),
            port: 0,
            latency: 50,
            loss: 0.0,
            delay_ms: Some(0),
            lag_ms: Some(0),
            packets: None,
            kbps_in: 0.0,
            kbps_out: 0.0,
            opp_pkt_b: 0,
            clk_cli_ms: Some(clk_cli),
            clk_srv_ms: Some(clk_srv),
            reg_cycles: 0,
            reg_period_ms: 0,
        }
    }

    #[test]
    fn clocks_total_equals_you_minus_other() {
        // The (total: …) on the clocks line is always you − opp/server, both modes,
        // including a large negative client-server gap.
        assert!(lines(&match_status(true, 123, 10))[4].ends_with("(total: +113 ms)"));
        assert!(lines(&match_status(false, 12, 3751))[4].ends_with("(total: -3739 ms)"));
    }

    #[test]
    fn game_packets_line_shows_received_and_clean_out_of_54() {
        let mut s = match_status(true, 0, 0);
        if let Status::Match { packets, .. } = &mut s {
            *packets = Some((52, 50));
        }
        assert_eq!(
            lines(&s)[6],
            "game packets/s   received 52/54   clean 50/54"
        );
        assert_eq!(lines(&Status::Waiting)[6], "");
    }

    #[test]
    fn every_flash_kind_is_wired() {
        // Each flash kind must have a label and a color, so a new kind can't ship
        // half-wired (no silent blank/black flash).
        for k in [
            Flash::Hold,
            Flash::Starve,
            Flash::Spike,
            Flash::Bunch,
            Flash::Reorder,
            Flash::Dup,
            Flash::DelayUp,
            Flash::DelayDown,
            Flash::DriftUp,
            Flash::DriftDown,
            Flash::Sync,
            Flash::Manip,
            Flash::GapUp,
            Flash::GapDown,
            Flash::Slip,
        ] {
            assert!(!k.label().is_empty(), "{k:?} needs a label");
            assert!(k.rgb() != 0, "{k:?} needs a color");
        }
    }
}
