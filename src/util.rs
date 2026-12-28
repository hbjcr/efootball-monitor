//! Time formatting and console helpers.

use chrono::{DateTime, Local, TimeZone};
use std::io::Write;

/// Microseconds since the Unix epoch (pcap timestamps and wall clock share this base).
pub type Micros = i64;

pub fn now_micros() -> Micros {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    d.as_micros() as Micros
}

// --- Diagnostic tracing (off unless EFM_TRACE is set) ------------------------
// Prints a timestamped, thread-labelled line to stderr so that, when the
// overlay/live path hangs, the last line shows which thread stopped and where.
// Enable with EFM_TRACE=1; capture with `... 2> trace.txt`.
static TRACE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRACE_T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn trace_init() {
    if std::env::var_os("EFM_TRACE").is_some() {
        TRACE_T0.get_or_init(std::time::Instant::now);
        TRACE_ON.store(true, std::sync::atomic::Ordering::Relaxed);
        eprintln!("[efm-trace] tracing enabled");
    }
}

pub fn trace(msg: &str) {
    if TRACE_ON.load(std::sync::atomic::Ordering::Relaxed) {
        let ms = TRACE_T0
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis();
        eprintln!("[efm-trace +{ms}ms] {msg}");
    }
}

fn local(ts: Micros) -> DateTime<Local> {
    Local
        .timestamp_opt(
            ts.div_euclid(1_000_000),
            (ts.rem_euclid(1_000_000) * 1000) as u32,
        )
        .single()
        .unwrap_or_else(Local::now)
}

/// TimeString type 1: `%Y/%m/%d %H:%M:%S`, local time.
pub fn fmt_full(ts: Micros) -> String {
    local(ts).format("%Y/%m/%d %H:%M:%S").to_string()
}

/// `%H:%M`, local time.
pub fn fmt_hm(ts: Micros) -> String {
    local(ts).format("%H:%M").to_string()
}

/// TimeString type 3: `%H:%M:%S`, local time.
pub fn fmt_hms(ts: Micros) -> String {
    local(ts).format("%H:%M:%S").to_string()
}

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static QUIET: AtomicBool = AtomicBool::new(false);
static ASCII: AtomicBool = AtomicBool::new(false);
/// A live status line is on screen (no newline yet).
static STATUS: AtomicBool = AtomicBool::new(false);

/// Silence the live console output (used by `replay --summary`).
pub fn set_quiet(q: bool) {
    QUIET.store(q, Relaxed);
}

/// Plain ASCII output for consoles without Unicode block characters.
pub fn set_ascii(a: bool) {
    ASCII.store(a, Relaxed);
}

fn ascii() -> bool {
    ASCII.load(Relaxed)
}

const CLEAR_LINE: &str = "\r\x1b[2K";
// Disable/enable the terminal's line autowrap (DECAWM). The live status line
// can be wider than the console; with autowrap on it spills onto a second
// physical row that CLEAR_LINE (one row) can't erase, leaving artifacts. We
// turn autowrap off just for that line so an over-wide line is clipped to one
// row, then turn it back on so normal multi-line output is unaffected.
const WRAP_OFF: &str = "\x1b[?7l";
const WRAP_ON: &str = "\x1b[?7h";

/// print + flush. Clears the live status line first, if any.
pub fn out(s: impl AsRef<str>) {
    if QUIET.load(Relaxed) {
        return;
    }
    let mut o = std::io::stdout().lock();
    if STATUS.swap(false, Relaxed) {
        let _ = o.write_all(CLEAR_LINE.as_bytes());
    }
    let _ = o.write_all(s.as_ref().as_bytes());
    let _ = o.flush();
}

/// Redraw the single live status line (no newline).
pub fn status_line(s: &str) {
    if QUIET.load(Relaxed) {
        return;
    }
    let mut o = std::io::stdout().lock();
    let _ = write!(o, "{WRAP_OFF}{CLEAR_LINE}{s}{WRAP_ON}");
    let _ = o.flush();
    STATUS.store(true, Relaxed);
}

/// Keep the current status line on screen (ends it with a newline).
pub fn keep_status_line() {
    if STATUS.swap(false, Relaxed) && !QUIET.load(Relaxed) {
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(b"\n");
        let _ = o.flush();
    }
}

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const GREEN: &str = "\x1b[32;1m";
pub const YELLOW: &str = "\x1b[33;1m";
pub const ORANGE: &str = "\x1b[38;5;208m";
pub const RED: &str = "\x1b[31;1m";

/// Latency level 0..=7: <30 <50 <75 <100 <150 <200 <400, else 7.
pub fn level(ms: i64) -> usize {
    [30, 50, 75, 100, 150, 200, 400]
        .iter()
        .position(|&t| ms < t)
        .unwrap_or(7)
}

pub fn latency_color(ms: i64) -> &'static str {
    match level(ms) {
        0 | 1 => GREEN,
        2 | 3 => YELLOW,
        4 | 5 => ORANGE,
        _ => RED,
    }
}

/// `41 ms` colored by latency, or `no answer`.
pub fn fmt_ms(ms: i64) -> String {
    if ms >= 1000 {
        format!("{RED}no answer{RESET}")
    } else {
        format!("{}{ms} ms{RESET}", latency_color(ms))
    }
}

/// One colored bar per sample, taller = slower.
pub fn sparkline(samples: &[i64]) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    const PLAIN: [char; 8] = ['_', '.', ',', '-', '=', '+', '*', '#'];
    let set = if ascii() { &PLAIN } else { &BLOCKS };
    let mut s = String::new();
    let mut color = "";
    for &ms in samples {
        let c = latency_color(ms);
        if c != color {
            s.push_str(c);
            color = c;
        }
        s.push(set[level(ms)]);
    }
    s.push_str(RESET);
    s
}

/// `── title ─────…` (60 columns).
pub fn rule(title: &str) -> String {
    let c = if ascii() { "-" } else { "─" };
    let head = format!("{c}{c} {title} ");
    let n = 60usize.saturating_sub(head.chars().count());
    format!("{DIM}{head}{}{RESET}", c.repeat(n))
}

/// A table cell: text and an optional color.
pub type Cell = (String, &'static str);

/// Aligned text table with a dim header and separator. `right[i]` right-aligns column i.
pub fn table(header: &[&str], rows: &[Vec<Cell>], right: &[bool]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, (text, _)) in row.iter().enumerate() {
            widths[i] = widths[i].max(text.chars().count());
        }
    }
    let pad = |i: usize, text: &str| {
        let n = widths[i].saturating_sub(text.chars().count());
        if right.get(i).copied().unwrap_or(false) {
            format!("{}{text}", " ".repeat(n))
        } else {
            format!("{text}{}", " ".repeat(n))
        }
    };
    let line = |cells: Vec<String>| format!("  {}\n", cells.join("  ").trim_end());
    let mut s = String::new();
    let head: Vec<String> = header.iter().enumerate().map(|(i, h)| pad(i, h)).collect();
    s.push_str(&format!("{DIM}{}{RESET}", line(head)));
    let c = if ascii() { "-" } else { "─" };
    let sep: Vec<String> = widths.iter().map(|&w| c.repeat(w)).collect();
    s.push_str(&format!("{DIM}{}{RESET}", line(sep)));
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, (text, color))| {
                if color.is_empty() {
                    pad(i, text)
                } else {
                    format!("{color}{}{RESET}", pad(i, text))
                }
            })
            .collect();
        s.push_str(&line(cells));
    }
    s
}

/// Accept/decline hint from the latency at match start.
pub fn verdict(ms: i64, max_ping: i64) -> String {
    if ms <= 0 {
        return format!("{DIM}measuring...{RESET}");
    }
    if ms >= max_ping {
        format!("{RED}FAR{RESET} - consider declining")
    } else if ms < max_ping.min(60) {
        format!("{GREEN}GOOD{RESET}")
    } else {
        format!("{YELLOW}OK{RESET}")
    }
}

/// `9 min 28 s`, `45 s`.
pub fn fmt_duration(s: i64) -> String {
    if s >= 60 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

/// `mm:ss`.
pub fn fmt_clock(s: i64) -> String {
    format!("{:02}:{:02}", s / 60, s % 60)
}

pub const HELP: &str = "\
Commands (type, then Enter):
  speed     in-game speed test results for every Konami server
  servers   speed test servers found so far
  help      this help

Ping graph: one bar per second, taller = slower. Green < 50 ms, yellow < 100 ms,
orange < 200 ms, red above (or no answer).
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_verdicts() {
        assert_eq!(level(10), 0);
        assert_eq!(level(99), 3);
        assert_eq!(level(5000), 7);
        assert!(verdict(30, 120).contains("GOOD"));
        assert!(verdict(90, 120).contains("OK"));
        assert!(verdict(180, 120).contains("FAR"));
        assert_eq!(fmt_duration(568), "9 min 28 s");
        assert_eq!(fmt_duration(45), "45 s");
    }

    #[test]
    fn table_alignment() {
        set_ascii(true);
        let rows = vec![
            vec![("Tokyo".to_string(), ""), ("35 ms".to_string(), "")],
            vec![("Johannesburg".to_string(), ""), ("240 ms".to_string(), "")],
        ];
        let t = table(&["Server", "Avg"], &rows, &[false, true]);
        set_ascii(false);
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[2].ends_with("Tokyo          35 ms"), "{t}");
        assert!(lines[3].ends_with("Johannesburg  240 ms"), "{t}");
    }
}
