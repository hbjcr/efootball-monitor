# Changelog

## 0.2.0-beta.14 — 2026-12-27

* **Added: `EFM_TRACE` diagnostic tracing for the overlay-freeze investigation.** Setting the
  `EFM_TRACE=1` environment variable makes the monitor print high-resolution timing traces to
  stderr from the probe/tick threads, the capture-thread heartbeat, and each stage of the overlay's
  paint and chart drawing, so a freeze (such as the one seen when a peer disconnects and the game
  pulls them back) can be pinpointed to the exact stage. Off by default, with no cost when the
  variable is unset.

## 0.2.0-beta.13 — 2026-12-27

* **Fix: console artifacts from the live status line.** On a console narrower than the status line,
  the line wrapped onto a second row that the one-line clear could not erase, so each refresh left
  behind the wrapped remainder. The status line now disables terminal autowrap while it draws, so it
  stays on a single row and redraws cleanly. On a console narrower than the full line the right edge
  (the game-packets readout and the match clock) is clipped rather than wrapped.

## 0.2.0-beta.12 — 2026-12-26

* **New: game packets per second, out of the 54 expected.** The overlay and the live status line show
  `game packets/s   received N/54   clean N/54`: how many game packets arrived in the last second, and
  how many of those were clean (not a `SLIP`, a `HOLD`, a duplicate or out of order). Works in
  peer-to-peer and client-server. The per-minute line and the match summary show the averages. The
  count uses the same rules as efootball-anticheat, and it is taken before that tool drops anything.

## 0.2.0-beta.11 — 2026-12-26

* **New signature: frame-rate modulation (the "send fewer" method).** Found in a capture where
  the opponent's per-packet `SLIP`/`HOLD` signatures were filtered out yet the clock still
  regulated. There are two ways to bend the 54 fps window: **send frames late** (hold-and-release
  — deferred frames catch up in a burst, recovery rate > 54/s, leaves blockable `SLIP`/`HOLD`),
  or **send fewer frames** — 50–53 of the 54, the missing ones never sent. The "send fewer" case
  has no anomalous packets at all: contiguous sequence, every frame on time and in order,
  near-zero loss, recovery at exactly 54/s (no catch-up). Nothing to block packet-by-packet. The
  tool now flags it: `Frame-rate modulation - opponent's send rate held near N/s (normal 54/s)
  for Ms, loss near zero`, when the inbound rate sits below 53/s (above a collapse) for ≥20 s with
  loss under 1%. "Frame starvation" is reclassified in the docs as a symptom of either method,
  not a method itself.

* **Fix: P2P input delay swung by thousands of ms and didn't match the log.** beta.9 based
  P2P input delay on the clock gap `you − opponent`, but *our own* send clock (`you`) turned
  out to carry our local send stutter (menus, pauses, frame-rate dips) and spiked to ±9800 ms
  — swamping the real signal and making the overlay and the `delay_change` log disagree.
  Input delay is now the **opponent's send-clock deviation alone** (the induced delay the
  manipulation actually creates), which on the 2b capture reads a sane −276…+947 ms and is
  the same value in the overlay and the log. The `GAP`/`clock_gap_change` event is on the same
  opponent-clock signal. The clocks line still shows both raw clocks (`you`/`opp`) for
  diagnostics — note `you` is our own send clock and can spike during our pauses.

## 0.2.0-beta.9 — 2026-12-26

* **Input delay now reflects the manipulation (and logs it).** P2P input delay was the
  probe round-trip, which a gap-steering cheat doesn't touch — so it sat flat (~90 ms)
  through an attack and never produced a `delay_change` log entry. Input delay is now the
  induced **clock gap** (our send clock − the opponent's — the same value as the clocks
  line's `total`), so it climbs with the manipulation and the delay-change detector fires
  throughout. On a real P2P manipulation capture this took `delay_change` from 2 events to
  ~85, tracking the gap up to ~1.2 s and back (the sawtooth). The probe round-trip is kept
  internally for the spike / flat-line signatures; `ping` still shows network latency.
* **New `SLIP` event.** A packet whose sequence stalls or jumps relative to the clock —
  the opponent holding frames then releasing them — is the per-packet gap-steering
  signature (`arrival_gap − seq_advance × 18.5 ms` beyond 40 ms), distinct from a late
  inter-arrival (`HOLD`). It flashes `SLIP` on the overlay, is counted in the summary, and
  raises a `slip` hook event (coalesced to at most one per second so it can't flood hooks).
* **Renamed the `regulation` hook event to `network_manipulation`** to match the overlay
  and summary wording. Same fields (`shape`, `cycles`, `period_ms`, `floor_ms`, `amp_ms`,
  `drives`); it still fires the moment manipulation is confirmed.
* **`update holdup` is single-source.** The P2P per-minute recap used a separate stall
  counter from the overlay and summary; all three now read the shared `Holdup` tracker, so
  the number is consistent everywhere.
* **Phase re-anchoring at pauses.** A real stream pause/resync (inbound or outbound gap
  over 250 ms) re-anchors the send-clock phase, so a half-time or match-boundary
  discontinuity no longer reads as multi-second input delay or fires a false `SLIP`.
* **Consistency tests** covering the indicators: input delay is the clock gap (and reacts
  to a stall), the clocks `total` equals you − opp/server, `SLIP` fires on a seq-vs-clock
  jump, and every flash kind has a label and color.

## 0.2.0-beta.8 — 2026-12-26

* **The clock gap now flashes as it moves — the live signal of gap-steering.** A
  gap-steering cheat moves the clock gap (`you − opp/server`, the overlay's `total`) in
  steps too small to trip `HOLD`/`SYNC`/`SPIKE` (those need gross stream disruption), so
  during that kind of manipulation nothing flashed except the `MANIP` verdict. A new
  `GAP ↑`/`GAP ↓` flash fires on each ≥100 ms step of the gap, and a matching
  `clock_gap_change` hook event carries `delta_ms` and `total_ms`. Now the manipulation is
  visible as it happens, not just named. (On a real P2P manipulation capture this fired
  174 times, tracking the gap climbing one-sided.)

## 0.2.0-beta.7 — 2026-12-26

* **Network manipulation now flashes on the overlay.** Previously the detector only
  updated the persistent `⚠ NETWORK MANIPULATION` line and the console/hook — it never
  fired an overlay event, so nothing flashed when manipulation was detected even though
  the other event flashes worked. A new `MANIP` flash now fires on **each** detected
  injection instance (once confirmed), so manipulation shows live in the event strip like
  the packet events do.

* **Overlay rebuilt for clarity — every readout on its own row, nothing overlapping.**
  The window is wider (560 px) and each line stands alone, top to bottom: mode header,
  opponent/server name, IP, the `ping / loss / input delay / update holdup` stats, the
  clocks line, then the network-manipulation line. This replaces the cramped layout where
  the indicator ran into the chart legend and the stats were squeezed onto the IP row.
* **Renamed the live cheat indicator `⟲ REGULATED` → `⚠ NETWORK MANIPULATION`.** It now
  reads `⚠ NETWORK MANIPULATION: N instances, ~Ts intervals` on its own red line — plain
  language for the same detection (N one-sided injection cycles at a ~T-second cadence),
  in both modes. The detector itself is unchanged.
* **`update holdup` is always shown in the overlay** (reads `0 ms` when the inbound stream
  has no accumulated dead air), instead of appearing only once holdup built up.
* **Clocks line now shows the net gap.** `clocks you +X ms   opp/server +Y ms` gains
  `(total: Z ms)` at the end, where `Z = you − opp/server` — the one-sided lead/lag the two
  motion gauges net out to.

## 0.2.0-beta.5 — 2026-12-25

* **Terminology: consistent metric names across both modes.** The primary delay metric is
  now labelled **`input delay`** in client-server too (it was `clock drift`) — it is what
  the player feels, and one name across modes is clearer; the mechanism (the server's
  send-clock drift) is kept on record in the context line and docs. The P2P `lag` metric is
  renamed **`update holdup`** and is now computed in **both** modes: accumulated dead air in
  the stream you receive (opponent in P2P, relay download in C-S) — time the other side's
  game-state updates failed to arrive on schedule. `ping` is unchanged (already consistent).
* **Hooks: new `regulation` event, and a fix so `match_end` always fires.** The confirmed
  clock-regulation call-out now also fires a `regulation` hook event (fields: `shape`,
  `cycles`, `period_ms`, `floor_ms`, `amp_ms`, `drives`) the moment it confirms, so it
  reaches `--hook` consumers, not just the summary. Fixed a bug where end-of-match events
  (`match_end`, a late `regulation`) were dropped: the hook worker is now drained and joined
  on shutdown instead of dying with the process. `delay_change`'s `metric` field is now
  `input_delay` in both modes (was `clock_drift` in C-S), matching the label; the `mode`
  field still distinguishes the two.
* **New: clock-regulation detector — the automated "sawtooth" cheat.** Detects a
  controller that holds a one-sided timing advantage by re-injecting delay whenever
  it decays back toward a setpoint. Works in **both** modes off the send clocks:
  in peer-to-peer it is a decaying **sawtooth** on the clock gap (your clock collapses
  toward the opponent's, then is thrown back up one-sided, ~every 30 s); in
  client-server it is a banking **ratchet** on the drift level (driven up in one-sided
  steps that net upward, though the level does recover between them).
  Two indicators:
  * **Live overlay** — `⟲ REGULATED N× ~Ts` appears next to the clocks once several
    one-sided cycles have accrued, with the cycle count and median period.
  * **Match summary** — a `Clock regulation (one-sided sawtooth|ratchet)` line with the
    evidence (cycles/steps, period, gap floor/plateau, top-up/step, which clock is
    driven), and — only when strictly confirmed — a `⚠ CONFIRMED automated network
    manipulation` call-out. This is the one signal the tool names as a confirmed cheat,
    because a one-sided, periodic, decay≈refill pattern cannot come from a normal
    connection or an engine resync (those move both clocks and are irregular). The
    ambiguous signals (holds, lag, input delay) remain evidence-only, you-decide.
  * Validated on captures: fires on every match flagged as manipulated (P2P and the
    C-S ratchet) and stays silent on a clean client-server reference.

## 0.2.0-beta.4 — 2026-12-25

* **New: the `clocks` line now works in peer-to-peer too, so the overlay reads the
  same way in both modes.** P2P matches now show `clocks   you +N ms   opp +M ms`,
  the direct analogue of the client-server `clocks   you +N ms   server +M ms`:
  each side's send-clock deviation from its own steady rate, using the identical
  fast-EMA−slow-EMA gauge. `you` is computed from your own outbound sequence vs your
  transmit clock (clean, no network noise); `opp` from the opponent's inbound sequence
  vs arrival (EMA-smoothed, so delivery holds show as transient spikes).

  This fills the P2P blind spot: holds, lag, input delay and jitter all describe the
  *stream*, but none showed the client itself **falling behind in simulation time** —
  the thing the client-server clock drift makes obvious. In P2P each peer's packet
  sequence advances with its simulation tick, so a client that gets behind emits
  sequence slower than wall-clock, and the `clocks` line now surfaces it live. The
  fast−slow gauge cancels the benign crystal-skew between two PCs (the slow EMA
  absorbs it) and shows only the stepped, one-directional slip that manipulation
  produces. Reads ~0 in calm play, spikes while a clock is moving, settles back.

## 0.2.0-beta.3 — 2026-12-25

* **Fix: the overlay `clocks` line now reports live movement, not a since-kickoff running total.** Each side (`clocks
  you +N ms   server +M ms`) is now the *current* deviation of that send clock from its own steady rate (a fast EMA
  minus a slow EMA of its slip). In calm play both read near 0 even after a long match, and they spike only while a
  clock is actually moving (a pause, a stall, a ratchet step), then settle back toward 0. This removes the confusing
  case where the clocks read e.g. `you +2642 ms / server +985 ms` while `clock drift` was `0 ms`: those large numbers
  were accumulated slip, not a live divergence. `clock drift` is unchanged — it remains the accumulated divergence from
  the match's best moment; the clocks line is now the instantaneous rate of change behind it.
* **Fix: the overlay `lag` reading is now a live gauge, not a running total.** On the overlay, P2P `lag` is now the
  inbound stall time within the **last 15 seconds**, so it rises during a throttle burst and falls back toward 0 as
  clean packets arrive — like real lag. It previously showed the match-cumulative stall, which could only ever climb
  (an odometer on a dashboard). The cumulative total is retained for the per-minute recap and match summary
  (`lag N ms (match)`), where a lifetime total is what you want. This makes **every overlay stat a live gauge** —
  ping, loss (per-group), clock drift, input delay, send rates, the clocks line and now lag all rise and fall with
  current conditions; cumulative figures live only in the summary.
* **New: lag is shown in milliseconds** (overlay, recap and summary) instead of `X.Xs`, matching the units used
  everywhere else.
* **Change: the match-summary line is highlighted** (bold green) so it stands out from the per-minute recap above it.
* **Change: the drift-change beep now fires on reductions too.** With `--sound`, the overlay beeps when clock drift (or
  input delay) *falls*, not only when it rises, so you hear recoveries as well as spikes.

## 0.2.0-beta.2 — 2026-12-25

* **New: event hooks (`--hook`).** Run any command when the monitor detects an event — log to a database, push to
  Logstash/Elasticsearch, fire a desktop notification, trigger your own script. The event is handed to the command as a
  one-line JSON object on **stdin** and as **`EFM_*` environment variables**, so both `curl --data-binary @-` and
  `$EFM_DELTA_MS` work. Repeat `--hook` to run several commands. Example:
  `--hook 'curl -s localhost:9600 --data-binary @-'`.
  * Events: `match_start`, `delay_change` (clock drift or input delay, with `delta_ms`/`current_ms` and, in
    client-server, which clock moved and when), `sync_window`, `loss_change`, `ping_spike`, `signature`, `match_end`.
    Every event also carries `event`, `time`, `t_us`, `mode`, `remote`, `port`.
  * Hooks run on a background thread with a bounded queue, so a slow or stuck hook never blocks packet capture; if the
    queue fills, events are dropped and counted (reported at match end) rather than stalling capture.
  * Works live and in `replay`, so you can develop a hook against a recorded capture. Passive as ever — it reads the
    monitor's own events and runs a local command; it never touches the game or the network.

## 0.2.0-beta.1 — 2026-12-25

* **Correction: client-server "input delay" is now called "clock drift".** The number itself is unchanged, but it was
  misnamed. It relied on a field we read as the server acknowledging your uploads. In two full matches (about 146,000
  packets each way) that field only ever repeated the server's own packet counter plus a constant. What the number
  really shows is how far the server's clock and yours moved apart, not how late your inputs were applied.
  * The **"Latency inflation" signature is now "Clock drift"** and no longer calls itself a download-throttle footprint.
    It fires under the same conditions as before, and states only what was measured.
  * Peer-to-peer input delay is a real round-trip measurement and is **not** affected.
  * The `matchlogs.csv` column names are unchanged, so existing logs keep working.
  * If you quoted a client-server input delay from 0.1.0 or a beta in a report, please correct it.
* **Both send clocks shown side by side (client-server).** The overlay gains a `clocks  you +N ms   server +M ms` line,
  and each `clock drift change` line now says which clock moved and what was happening — `(server clock moved, at a sync
  window)`, `(your clock moved, during a pause)`, or `in open play`. A step in open play with no pause or sync near it is
  the kind worth a closer look. Observational: it reports which clock moved, never why.
* **New: input echo (client-server, experimental).** Measures how long the server takes to return your own inputs. The
  relay's packets grow and shrink with your uploads a fixed short time after you send them, so the lag can be read from
  packet sizes alone, without decoding the encrypted payload. Shown in the per-minute recap (`input echo ~N ms`) and
  in the match summary. It includes the network round trip and is accurate to about one packet slot (~18.5 ms).
  * It is a direct look at your inputs, which clock drift is not.
  * It is a measurement, not a signature: nothing is flagged from it. A low echo does not prove the match felt
    responsive, because it cannot show when an input takes effect in the game or appears on screen.
  * Checked on three real matches, with delays injected into a real capture, and with deliberately mismatched streams
    as a negative control. In the match whose clock drift reached 741 ms, the echo stayed at ~12 ms throughout.

## 0.1.0 — 2026-12-23

First production release. Finalizes the `0.1.0-beta` series below into a stable build. What it does:

* **Match detection** — identifies each eFootball match as client-server (Konami relay) or peer-to-peer, with the
  server's cloud provider and region, or the opponent's country/city (with IP2Location), shown before you accept.
* **Live connection quality** — latency every second with a GOOD/OK/FAR hint and a sparkline, packet loss with
  change alerts, and the game's pre-match speed test to every Konami server.
* **Input delay** — the lag the netcode adds on top of ping, reported per minute as a floor/peak range in both modes
  (client-server ack-offset, peer-to-peer probe round-trip), with sustained changes surfaced as they happen.
* **Network-manipulation signatures** — named, evidence-bearing observations (latency inflation, hold-and-release
  stream throttling, frame starvation, injected latency spikes, send-rate cap), live and in the match summary, plus
  engine sync-window detection. Reported as data for you to judge — never as a verdict.
* **Overlay (Windows)** — an always-on-top window with the match, the stats line, and a live send-rate chart with
  speed/time axes.
* **History and captures** — every match logged to `matchlogs.csv`; record to `.pcap`, replay, and anonymize for
  sharing.

Passive capture only (like Wireshark): it never sends, injects, delays or alters a packet, and never touches the
game's files or memory. Windows and Linux. Detection rests on reverse-engineered, undocumented fields that a game
update may change; see [docs/DETECTION.md](docs/DETECTION.md) and [docs/PROTOCOL.md](docs/PROTOCOL.md).

## 0.1.0-beta.19 — 2026-12-23

* **Input delay is reported as measured, not adjusted by assumption.** We investigated re-anchoring the input-delay
  baseline at each engine resync, so that a one-time offset step a resync can introduce would not read as sustained
  input delay (a case where a value held for minutes but was not felt). Validated against real captures, it also
  erased a genuine latency-inflation cheat: the same case that dropped a benign held value to zero collapsed a real
  `avg 388 ms, peak 741 ms` inflation to `avg 39 ms` and flipped its rise/recovery balance, nearly hiding it. A benign
  post-resync step and a real inflation are identical on the wire, so the re-anchor was **not shipped** — the monitor
  continues to report the measured server-ack offset faithfully and lets the signature thresholds (which already
  classified both cases correctly) and the reader draw the conclusion. Accuracy over interpretation.
* Bundles the beta.18 changes below (beta.18 was not released separately).

## 0.1.0-beta.18 — 2026-12-23

* **Overlay stats line tidied.** The opponent packet size (`opp N B`) is removed from the overlay — it is still
  reported in the terminal per-minute recap and the match summary. The first stat is now labelled `ping` (`ping N ms`)
  so it reads distinctly from the input-delay indicator next to it.
* **Download line back on the chart.** The send-rate chart again draws a light-blue download line over its translucent
  blue band, alongside the light-green upload line.
* **Documentation refreshed.** README brought up to date with the current overlay, flags (overlay and IP on by
  default) and output formats; a new `docs/DETECTION.md` documents how each metric and signature is detected. The
  French README was removed and the docs now cover Windows and Linux only.

## 0.1.0-beta.17 — 2026-12-23

* **Latency-inflation detector no longer blinded by a single ping spike.** The "flat ping" gate judged flatness by the
  match-wide spread (`max − min`), so one transient blip (e.g. 33 ms on an otherwise 13–15 ms line) could disqualify a
  whole match and print "No clear latency inflation" even as input delay ratcheted to 741 ms. It now gates on how far
  the average sits above the floor (`avg − min`), which a lone outlier barely moves. Unit-tested against the
  false-negative case and a genuinely jittery line (which stays not-flat, so no new false positives). Only manifested
  on live measured ping; a replay derives a flat RTT.
* **Colored chips back in the chart legend**, alongside the down/up arrows and values.

## 0.1.0-beta.16 — 2026-12-23

* **Consistent input-delay naming, one metric qualified everywhere.** The live line, overlay and file overlay show
  `input delay N ms` (the current value); the per-minute recap shows `input delay — floor F ms · peak P ms`; a
  sustained change is `input delay change: +N ms → now C ms`; the summary is `input delay — avg A ms · peak P ms ·
  N rises · M recoveries (match)`. No two readings share an ambiguous bare number.
* **Recaps show floor + peak instead of the instantaneous value.** The floor is the quiet baseline that minute (a
  floor creeping off ping is the inflation tell); the peak is the worst. Client-server floor is the minimum ack-offset
  that minute; P2P floor is the minimum probe-RTT.
* **Chart axes.** The overlay send-rate chart now has a speed axis (KB/s, labelled horizontal gridlines on a rounded
  scale) and a time axis (labelled vertical gridlines every 60 s back from `now`), a reference grid, and a larger
  legend with the KB/s unit restored.

## 0.1.0-beta.15 — 2026-12-23

* **Chart lines made distinguishable.** Download is drawn as the filled band only (the redundant edge line that merged
  with the upload line when up ≈ down is gone), upload as the single line on top; gridlines are drawn over the fill so
  they stay visible; the legend uses arrows instead of words and drops the inline title.
* **Opponent/server port on the IP line** (`148.74.62.155:32019`).

## 0.1.0-beta.14 — 2026-12-23

* **Overlay UX overhaul for the send-rate chart.** Wider window so the opponent name and the readout no longer clip;
  the live down/up KB/s moved off the crowded stats line into the chart legend with colored chips and current values;
  a faint reference grid; a translucent fill under the download line.

## 0.1.0-beta.13 — 2026-12-22

* **Send-rate sparkline in the overlay.** The overlay now draws a live line chart of download (blue) and upload
  (green) KB/s over the last few minutes (1 Hz samples, auto-scaled, peak value labelled), so the up/down balance
  and trend are visible at a glance. The overlay window is taller to fit it; history resets each match.

## 0.1.0-beta.12 — 2026-12-22

* **Opponent packet-size readout (P2P), live + summary.** New observational metric: the average payload size of
  the opponent's stream, shown per-minute in the recap (`opp pkt N B`), in the match summary, and live in the
  overlay. Larger payloads pack more redundant/catch-up frames, so this is a frame-packing proxy you can watch —
  surfaced as a neutral measurement, not a verdict.
* **Upload/download KB/s shown to 2 decimals** (recap, summary, overlay), so the small up/down difference is
  visible. In practice up and down are within ~1–2% and the direction varies by match; the "more uploaded"
  impression is a packet-count effect (more small upload packets vs fewer larger download packets), not bytes.
* **Send-rate sparkline in the overlay.** The overlay now draws a live line chart of download (blue) and upload
  (green) KB/s over the last few minutes (1 Hz samples, auto-scaled, peak value labelled), so the up/down balance
  and trend are visible at a glance. The overlay window is taller to fit it; history resets each match.
* **Sync-window events (both modes), live + summary.** Each engine sync/resync — the stream pausing (a >70 ms
  hold) then catching up in a burst — now fires a live `! … sync window - engine resync (stream paused ~N ms …)`
  log line and a `SYNC` overlay flash, with a match tally (`Sync windows (engine resync): N`). Detected from the
  inbound timing, so it works in P2P and client-server. One cluster of back-to-back holds counts once.
* **Did NOT ship a "staleness ms" metric.** Investigation of the outbound byte-5 field (the project note read it
  as "100 ms units since last received from peer") showed it is actually a ramping counter: in-play values form a
  uniform 1→144 ramp while packets keep arriving every ~18 ms, which is inconsistent with a time-since-received
  reading. Rather than print an unverified interpretation as fact, byte-5 is left out of the output pending a
  proper decode.

## 0.1.0-beta.11 — 2026-12-22

* **Send-rate meter (KB/s), both sides.** New `throughput` tracker measures the wire byte-rate of the stream you
  send and the stream you receive, in 1-second buckets (KB = 1024 B). Shown **live in the overlay** (`↓<recv>
  ↑<send> KB/s` on the stats line), in each per-minute recap (`you X KB/s (floor Y), opp/srv A KB/s (floor B)`),
  and in the summary (`Send rate - …`). The floor is the lowest non-stall second, so a sustained cap on either
  side's send rate is readable directly.
* **Scope, stated honestly:** in P2P the inbound stream is the opponent's own upload, so it is literally their
  send rate. In client-server the inbound is the Konami relay, not the opponent, so it is the server's downstream.
  A classic download-throttle caps the cheater's *receive* side, which you cannot see; this meter reads what each
  side *sends*, catching an outbound throttle / send-rate cap.
* **Conservative P2P `send_rate_cap` signature** (observational): fires only when the opponent's average send rate
  sits below half of yours with a real baseline, so symmetric healthy play (both ~the same KB/s) stays silent.
* Byte accounting is taken once per game packet at `on_packet` using the true UDP length + IPv4 header, covering
  the flow-matched C-S upload stream (whose message type varies per match) so your own send rate is counted.

## 0.1.0-beta.10 — 2026-12-22

* **Named the detected technique, live and in the summary, for both P2P and client-server.** Previously only P2P
  matches got named findings, and only in the end-of-match summary; client-server matches showed just the
  input-delay numbers. Now each network signature is announced as a live `! … signature: …` line the moment it is
  first detected (announce-once, no per-recap repeat), and the end summary lists the full set for both modes.
* **New client-server latency-inflation signature.** CS matches now get their own classifier (`cs_signatures`),
  since on that leg you see only the relay, not the opponent. It fires on a flat ping while input delay sits high
  and ratchets up without recovering — the download-throttle / latency-equalisation footprint (the Match 7 case).
  Tuned to the *sensitive* setting: it also flags a net upward ratchet (more rises than recoveries) before the
  delay is large. Keyed on time-averaged delay, not peak, so a kickoff warm-up spike does not false-positive
  (verified: the clean hbj capture with a 481 ms warm-up spike stays clean). Requires a flat, low-loss ping, so a
  genuinely bad line is not mistaken for inflation.
* **Wording is observational, not a verdict** — "Network signatures observed this match (you draw the
  conclusion)" — so the tool states what the stream showed and the player decides, keeping reports credible.
* `likely_cheats` now returns a stable `(kind, message)` so the live view can announce each signature exactly once.

## 0.1.0-beta.9 — 2026-12-21

* **Fixed input-delay detection that beta.7 weakened.** beta.7 added a 2.5 s "dwell": a delay change had to hold for a
  continuous 2.5 s before it was reported *or counted*. That silently swallowed every brief change — the per-resync
  spikes and even large momentary excursions — so the end-of-match summary under-reported badly (on one real capture it
  showed `peak 56 ms, 1 increase` when the delay had in fact touched **481 ms** and moved up and down many times). The
  dwell is gone. Peak, average, and the increase/decrease counts are now measured every packet, ungated, so the summary
  peak again matches what the per-minute lines show (481 ms, 907 ms on the test captures — identical to beta.6).
* **Live delay-change events now coalesce a continuous move into one event.** Instead of one line per 30 ms step (which
  turned a kickoff warm-up sweep into ~25 lines) or hiding brief spikes entirely, each *excursion* — a move away from a
  settled level to its turning point — reports once, the instant it reverses by 30 ms or after it stops advancing for
  0.5 s. A brief spike reports as a rise and then its recovery; a sustained climb reports once, carrying its full size.
  The summary's increase/decrease counts are these same excursions, so the counts and the live events reconcile.

* **Dropped the macOS build.** Releases now ship **linux-x64** and **windows-x64** only. eFootball has no native macOS
  client (the tool captures your own PC's game traffic), so a macOS binary served no one, and GitHub's macOS CI runners
  had become unavailable for this repo — stalling and cancelling, which blocked the whole release (beta.7 shipped no
  binaries for this reason). Removing it makes CI reliably green and every release publish.
* **Overlay is on by default** in live mode. Use `--no-overlay` to hide the always-on-top match window.
* **IP addresses are shown by default.** Use `--no-show-ip` to hide them (e.g. when streaming). (Was hidden by default
  behind `--show-ip`.)
* **Overlay: the opponent/server IP is on its own line**, and the window is a little taller to fit it, so the area/geo
  line and the IP no longer share one row.
* **Overlay: the version moved up next to the "efootball-monitor" title**, out of the bottom corner.
* **Per-minute peak input delay is back in the recap line** (`input delay 0 ms (peak 37 ms)`). beta.7 had removed it,
  which hid *brief* delay spikes: the live delay-change events are debounced (they only report changes that persist
  ~2.5 s, to filter kickoff/sync transients), so a short spike that reverts leaves no trace. On a match that looks quiet
  at the current-delay level, the per-minute peak reveals recurring brief spikes — e.g. a steady stream of short ~37 ms
  excursions every few seconds, the cadence of a per-client resync. The current delay stays the headline each minute;
  the peak sits beside it so nothing brief is lost. The overlay stays current-only, and the end-of-match summary still
  reports the sustained peak.

## 0.1.0-beta.7 — 2026-12-21

* **Input delay in milliseconds, everywhere.** The "slots" unit is gone from the live output, the overlay and the
  summary — input delay is reported in ms throughout.
* **Live delay-change events.** Each sustained change in input delay is surfaced the moment it happens, in both
  client-server (the server-ack delay) and peer-to-peer: `! <time> input delay increased <delta> ms (current input
  delay <N> ms)`, and `... recovered <delta> ms ...` on the way back down. A change must persist ~2.5 s before it is
  reported, which filters the fast sync transients (the delay sweeping up and back within a second or two around an
  engine resync); a stable delay produces no events, and reporting recoveries means every change references a value you
  actually saw.
* **Permanent delay readout + pop-up events in the overlay.** The current input delay is shown continuously (`-- ms`
  until first measured), and each sustained change pops up and fades like the P2P events — `DELAY ↑` (red) on an
  increase, `DELAY ↓` (green) on a recovery — in both match modes.
* **Sound on increase.** During live play the terminal bell rings on each input-delay increase, so you hear it ratchet
  up without watching the console. On by default; `--no-sound` turns it off. Silent during replay.
* **Richer end-of-match summary.** Reports the match's **average** and **peak** input delay plus the **count of
  sustained increases and decreases** (e.g. `input delay avg 167 ms, peak 259 ms, 5 increases, 3 decreases`), so one
  line tells you whether the delay was one spike or constant churn. The peak is the highest *sustained* delay, not a
  brief sync transient.
* **Plainer wording.** Aligned to standard terms: "bunched" → **bursts**, "micro-stalls" → **late packets**, and the
  opaque "p99 N" is now stated as its impact, "**99% within N ms**".

## 0.1.0-beta.6 — 2026-12-20

* **Opponent IP shown.** Peer-to-peer matches now print the opponent's address on the `Opponent:` line and in the
  overlay, without needing `--show-ip` — in P2P the address *is* the opponent, so it is always useful.
* **Overlay event notifications replace the coloured dots.** The "Christmas lights" were hard to read, so events now
  appear as short text labels — `HOLD`, `STARVE`, `SPIKE`, `BURST` — that pop up the moment the event happens and fade
  out over ~2.6 s, like toast notifications. Each is tinted by type but the word is the signal, so there is no colour
  code to memorise.
* **Accumulated lag.** The overlay now shows the total lag built up this match (`lag 14.0s`): the sum of all inbound
  stall time beyond one frame, i.e. how much the opponent's stream has cost you so far. Live, updated as it grows.
* **Post-match cheat summary.** When a peer-to-peer match ends, the tool now names the opponent's most likely methods
  with the evidence behind each — stream throttling (hold-and-release, with stall count and accumulated lag), injected
  latency spikes (peak vs baseline), frame starvation (how often your client reported not receiving their frames), and
  lag-switch bursts (one-sided loss with a flat round-trip). A clean match says so instead, and notes that receive-side
  or engine cheats leave no network signature. Example, from a real manipulated match: 106 stalls / ~14 s of lag, delay
  peaking 208 ms over a 58 ms baseline, 117 starvation reports.
* **Packet duplication and reordering detection.** Added two inbound-stream signals that round out coverage of generic
  network-manipulation tools (clumsy, Network Emulator, etc.): duplicate sequence numbers and out-of-order arrivals.
  The game never reuses a sequence number and real captures show zero of either, so any meaningful count is injected.
  Both appear live in the overlay (`DUP` / `REORDER`) and in the post-match summary.
* **Bandwidth-cap detection.** Measures inbound throughput in 1-second buckets; a sustained rate well below the ~54/s
  nominal (which the hold detector misses, because a cap is steady rather than a sharp gap) is named as a bandwidth cap
  in the summary, with the held rate and duration. Covers clumsy 0.3's new *Bandwidth* function.
* **Forced-disconnect / void detection.** Two signals for a pulled connection: the summary now flags a stream cut
  within ~2 s of a disruption ("possible forced disconnect / void attempt"), and a fresh P2P stream to the *same*
  opponent within 20 s of the last one ending is called out as a reconnect/void rather than mislabelled as a new match.
  This is the practical counterpart to clumsy 0.3's *Set TCP RST* (a TCP reset can't touch the UDP game stream
  directly; what matters is the disconnect it forces, which these catch).
* **clumsy coverage.** With the above, detectable coverage reaches five of clumsy 0.3's eight functions by direct
  signature (lag, drop, throttle, duplicate, out-of-order), plus bandwidth and the disconnect forced by Set TCP RST by
  effect. Only payload *tamper* stays invisible by design — the P2P payload is encrypted, so a corrupted body is
  indistinguishable from valid ciphertext without the game's key; only header corruption shows, as loss.

## 0.1.0-beta.5 — 2026-12-20

* The `--overlay` window now shows the build version, dim in the bottom-right corner.
* **Overlay event lights.** Peer-to-peer stream events now appear live in the overlay as coloured dots that pop at the
  right edge and drift left as they fade over ~1.8 s — the "Christmas lights" of match health. Yellow = a stream hold,
  orange = the opponent's client reports it is not receiving your frames (starvation), red = an input-delay spike well
  above the match baseline, blue = a catch-up burst right after a stall. A disruption burst (like the 403 ms event at
  19:59 in a recent capture) now lights up at a glance instead of needing a scan of the per-minute log. Timing/metadata
  only, so it works despite the encrypted payload.

## 0.1.0-beta.4 — 2026-12-20

* Experimental input-delay metric for **peer-to-peer** matches, the counterpart of the client-server metric: in P2P
  there is no relay and no sync-point accumulation, so it instead measures the one-way input delay directly from the
  game's own probe/reply packets (round-trip time net of the delay the opponent reports holding), plus the health of
  the opponent's inbound stream — loss, stalls (holds), duplicates and starvation signals. Shown once a minute, in the
  live status line, the end-of-match summary and the overlay; the same two `matchlogs.csv` columns are reused. It also
  raises a `one-sided loss … round-trip flat` alert, the signature of a deliberate inbound drop (lag switch) rather
  than real congestion. Self-disables if the packet rate does not look like a live P2P match. Validated against real
  P2P captures (the decode matches an independent reference decoder); note it surfaces network-side manipulation only —
  a receive-side or engine-state cheat can still be packet-invisible from a single vantage point.
* Full-resolution inter-arrival **jitter** metric for the inbound stream (both modes): per-minute jitter (p90−p50 of
  inter-arrival gaps), the p99 tail, a count of sub-hold "micro-stalls" (35–70 ms gaps that slip under the 70 ms hold
  detector), and a "bunched" fraction (back-to-back arrivals = catch-up after a hold-release). The micro-stall +
  bunching combination is the fingerprint of a brief hold-and-release throttle that a smoothed average hides. Timing
  only, so it works despite the encrypted payload.
* Fix: the first packet group of a match is no longer counted as loss. It always starts before capture does, so its
  partial fill was reported as phantom loss (e.g. a `worst loss 63.7%` on an otherwise clean match); loss is now
  measured only over groups seen start to end, in both the P2P and client-server paths.
* Added `tools/` capture-forensics scripts (the P2P and client-server stream decoders plus ack/rate/payload/entropy
  analyzers) used to investigate and validate the metrics above. Not part of the binary.

## 0.1.0-beta.3 — 2026-12-19

* Experimental input-delay metric for client-server matches: estimates the one-sided input delay that accumulates at
  the engine's ~120 s sync points (which a clean ping does not reveal), in sequence slots and milliseconds. Shown once
  a minute, in the live status line, in the end-of-match summary, and in the overlay (window and OBS text file); two
  columns added to `matchlogs.csv`. Decoded from reverse-engineered header counters (client sequence and the server's
  ack of it) and self-disables if the decode does not match the traffic. See the README for the method and caveats.
* Release workflow: builds the binary natively for linux-x64, macos-arm64 and windows-x64 and attaches the archives to
  the GitHub release on a version tag (or a published release).

## 0.1.0-beta.2 — 2026-11-09

* New terminal display: one block per match with a GOOD / OK / FAR hint (`--max-ping`), a live ping graph on a
  single line, readable loss alerts and end-of-match summary, speed test table.
* Exact figures next to the graph: min / avg / max over the last 30 s, a recap line every minute, and a
  `ping spike` alert when the ping goes over `--max-ping`.
* From the first real capture: quieter speed test (no line per discovered server, 10 best servers in the automatic
  summary, at most every 2 minutes, provider shown to tell servers in the same city apart); the initial latency is
  the first handshake; matches under 60 s are reported as not played; `asia-southeast3` (Bangkok) added.
* Speed test results (`speed`, `servers` and the automatic summary) shown as aligned tables with separate Server,
  Provider, Avg, Min, Answered and Lost columns.
* First regression test made from a real capture (`fixtures/real-2026-11-client-server.pcap`).
* IP addresses hidden by default (`--show-ip` to show them).
* Commands renamed: `speed`, `servers`, `help` (the old `sp` and `hh` still work).
* `--ascii` for consoles without Unicode block characters.
* Servers are shown by city and country (`Johannesburg, South Africa`) instead of the cloud region code, which is
  also more reliable than IP geolocation for cloud addresses. The `Region` column of `matchlogs.csv` changes accordingly.

## 0.1.0-beta.1 — 2026-11-09

First public version (beta: not yet validated on a large number of real matches).

* Detects client-server matches (Google Cloud and AWS relays) and peer-to-peer matches.
* Server latency probe (TCP connect, ICMP for port 5735), packet loss per message group.
* In-game speed test results for every Konami server, saved to `speedtest.txt`.
* Match history in `matchlogs.csv`.
* `--overlay` (Windows): small always-on-top window showing the server/opponent location and latency of the
  current match, to decide whether to accept it.
* Cloud region of servers from the providers' published IP ranges; optional IP2Location LITE geolocation.
* Windows (Npcap), Linux and macOS (libpcap).
* `--record` saves the game traffic to a pcap file; `replay` plays a pcap/pcapng capture back (no Npcap needed);
  `anonymize` makes a capture safe to share.
* Captures in `fixtures/` are replayed by `cargo test` as regression tests.
