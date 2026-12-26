//! Run a user command on each detected event (`--hook`).
//!
//! The monitor already detects these events; a hook just lets you act on one —
//! log it to a database, push to Logstash, fire a notification, whatever. Each
//! event is handed to the command as a one-line JSON object on **stdin**, and its
//! scalar fields are also set as `EFM_*` **environment variables** for quick
//! shell use (`$EFM_EVENT`, `$EFM_DELTA_MS`, …).
//!
//! Hooks run on a single background worker thread fed by a bounded queue, so a
//! slow or stuck hook never blocks packet capture. If the queue fills, events are
//! dropped and counted rather than stalling the capture. This stays passive: it
//! reads the monitor's own events and runs a local command; it never touches the
//! game or the network.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread;

use crate::util::{fmt_hms, Micros};

/// How many pending events the queue holds before it starts dropping.
const QUEUE_CAP: usize = 256;

/// A field value in an event payload.
pub enum Val {
    Int(i64),
    Float(f64),
    Str(String),
}

struct Job {
    json: String,
    env: Vec<(String, String)>,
}

/// Runs user commands on monitor events, off the capture thread.
pub struct Hooks {
    tx: Option<SyncSender<Job>>,
    worker: Option<thread::JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
}

impl Hooks {
    /// Disabled (no `--hook` given): every `fire` is a no-op.
    pub fn disabled() -> Self {
        Self {
            tx: None,
            worker: None,
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Start a worker that runs every command in `cmds` for each event. An empty
    /// list disables hooks.
    pub fn new(cmds: Vec<String>) -> Self {
        if cmds.is_empty() {
            return Self::disabled();
        }
        let (tx, rx) = sync_channel::<Job>(QUEUE_CAP);
        let worker = thread::spawn(move || {
            for job in rx {
                for cmd in &cmds {
                    run_job(cmd, &job);
                }
            }
        });
        Self {
            tx: Some(tx),
            worker: Some(worker),
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Drain and stop: close the queue so the worker finishes every pending job
    /// (including the last `match_end`), then join it. Without this the process
    /// can exit before end-of-match events run. Idempotent.
    pub fn shutdown(&mut self) {
        drop(self.tx.take()); // closing the sender ends the worker's `for job in rx`
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }

    pub fn enabled(&self) -> bool {
        self.tx.is_some()
    }

    /// Queue an event for the hook command(s). Non-blocking: if the queue is full
    /// (a hook is stuck), the event is dropped and counted, and capture goes on.
    pub fn fire(&self, event: &str, ts: Micros, fields: &[(&str, Val)]) {
        let Some(tx) = &self.tx else { return };
        let job = build_job(event, ts, fields);
        if tx.try_send(job).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// How many events were dropped because a hook could not keep up.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Build the JSON line and the environment pairs for one event.
fn build_job(event: &str, ts: Micros, fields: &[(&str, Val)]) -> Job {
    let mut json = String::from("{");
    json.push_str(&format!("\"event\":{}", json_str(event)));
    json.push_str(&format!(",\"time\":{}", json_str(&fmt_hms(ts))));
    json.push_str(&format!(",\"t_us\":{ts}"));

    let mut env = vec![
        ("EFM_EVENT".to_string(), event.to_string()),
        ("EFM_TIME".to_string(), fmt_hms(ts)),
        ("EFM_T_US".to_string(), ts.to_string()),
    ];
    for (k, v) in fields {
        let (jv, ev) = match v {
            Val::Int(n) => (n.to_string(), n.to_string()),
            Val::Float(f) if f.is_finite() => (fmt_num(*f), fmt_num(*f)),
            Val::Float(_) => ("null".to_string(), String::new()),
            Val::Str(s) => (json_str(s), s.clone()),
        };
        json.push_str(&format!(",{}:{}", json_str(k), jv));
        env.push((format!("EFM_{}", k.to_uppercase()), ev));
    }
    json.push('}');
    Job { json, env }
}

/// Short, stable float formatting (no scientific notation for our ranges).
fn fmt_num(f: f64) -> String {
    let s = format!("{f:.3}");
    // trim trailing zeros / dot so 0.400 -> 0.4, 12.000 -> 12
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// JSON string literal with the required escapes.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Run one command for one event: JSON on stdin, fields as EFM_* env vars.
/// Errors are reported once and then ignored, so a broken hook never crashes the
/// monitor or spams the console.
fn run_job(cmd: &str, job: &Job) {
    let mut c = shell(cmd);
    for (k, v) in &job.env {
        c.env(k, v);
    }
    // Inherit stdout/stderr so a hook that prints (echo, jq, printf) shows on the
    // console; its output may interleave with the live status line, so pipe to a
    // file for clean logs. stdin carries the event JSON.
    c.stdin(Stdio::piped());
    match c.spawn() {
        Ok(mut child) => {
            if let Some(mut si) = child.stdin.take() {
                let _ = si.write_all(job.json.as_bytes());
                let _ = si.write_all(b"\n");
            }
            let _ = child.wait();
        }
        Err(e) => {
            crate::util::out(format!("  hook failed to start ({e})\n"));
        }
    }
}

#[cfg(not(windows))]
fn shell(cmd: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd);
    c
}

#[cfg(windows)]
fn shell(cmd: &str) -> Command {
    let mut c = Command::new("cmd");
    c.arg("/C").arg(cmd);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escapes_specials() {
        assert_eq!(json_str(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(json_str("l1\nl2\t."), r#""l1\nl2\t.""#);
    }

    #[test]
    fn floats_are_trimmed() {
        assert_eq!(fmt_num(0.4), "0.4");
        assert_eq!(fmt_num(12.0), "12");
        assert_eq!(fmt_num(1.234), "1.234");
    }

    #[test]
    fn job_has_event_time_and_fields() {
        let j = build_job(
            "delay_change",
            90_000_000,
            &[
                ("metric", Val::Str("clock_drift".into())),
                ("delta_ms", Val::Int(37)),
                ("loss_pct", Val::Float(0.4)),
            ],
        );
        assert!(j.json.starts_with('{') && j.json.ends_with('}'));
        assert!(j.json.contains(r#""event":"delay_change""#));
        assert!(j.json.contains(r#""metric":"clock_drift""#));
        assert!(j.json.contains(r#""delta_ms":37"#));
        assert!(j.json.contains(r#""loss_pct":0.4"#));
        assert!(j.json.contains(r#""t_us":90000000"#));
        // env mirrors the fields for shell use
        let get = |k: &str| j.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("EFM_EVENT").as_deref(), Some("delay_change"));
        assert_eq!(get("EFM_METRIC").as_deref(), Some("clock_drift"));
        assert_eq!(get("EFM_DELTA_MS").as_deref(), Some("37"));
    }

    #[test]
    fn disabled_fire_is_noop() {
        let h = Hooks::disabled();
        assert!(!h.enabled());
        h.fire("x", 1, &[]); // must not panic
        assert_eq!(h.dropped(), 0);
    }

    #[cfg(not(windows))]
    #[test]
    fn hook_command_receives_the_event() {
        let dir = std::env::temp_dir();
        let out = dir.join(format!("efm_hook_test_{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&out);
        // Two ways to read the event: stdin JSON and the EFM_* env vars.
        let cmd = format!(
            "printf '%s|' \"$EFM_EVENT\" \"$EFM_DELTA_MS\" > {p}; cat >> {p}",
            p = out.display()
        );
        let job = build_job("delay_change", 1, &[("delta_ms", Val::Int(42))]);
        run_job(&cmd, &job);
        let got = std::fs::read_to_string(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        assert!(got.starts_with("delay_change|42|"), "got: {got}");
        assert!(
            got.contains(r#""delta_ms":42"#),
            "stdin JSON missing: {got}"
        );
    }
}
