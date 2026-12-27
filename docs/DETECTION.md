# How cheat detection works

This document explains the techniques the monitor uses to measure a connection and to flag the network footprints
that manipulation leaves behind. It is a companion to [PROTOCOL.md](PROTOCOL.md), which covers how matches and message
types are recognized in the first place.

Two principles run through all of it:

- **Passive only.** The tool reads a copy of the traffic, like Wireshark. It never sends, injects, delays or alters a
  packet. It can show you the footprint of a manipulation; it cannot cause or prevent one.
- **No verdicts.** Every signature is a named observation with the numbers behind it. The tool never labels a match
  "a cheat" — it surfaces what is out of the ordinary and leaves the conclusion to you. This is deliberate: a tool that
  cries cheat loses credibility the first time it is wrong, and several of these footprints have innocent explanations.

Everything below is derived from reverse-engineered, undocumented header fields and from packet timing. The timing
signals (arrival gaps, rates, loss) are ground truth from the capture; the counter-derived signals (clock drift, input delay,
frame starvation) depend on field interpretations that a game update could change, in which case those lines simply
stop appearing.

## The baseline: how the stream behaves normally

eFootball exchanges a steady **~54 packets per second each way**, in both client-server and peer-to-peer, regardless
of what is happening on the pitch. One packet is therefore one **slot** of ≈ `1000 / 54 ≈ 18.5 ms`. The rate stays
constant; what changes under load is the **payload size** (the engine packs more redundant/catch-up frames into each
packet as a client falls behind) and the **arrival timing**. Most detection keys off those two, not the rate.

Packet loss is counted per group of **256 messages**, in the server/opponent → you direction, and reported when it
moves by more than 4 points.

## Input delay

Both modes report the primary delay metric under one label, **input delay** — it is what the player feels, and keeping
one name across modes is less confusing. What it is measured from differs by mode, and that mechanism is kept here:
peer-to-peer measures a real round trip; client-server measures the server's **send-clock drift** (there is no direct
opponent round trip), plus the experimental **input echo**.

### Client-server: input delay (measured as send-clock drift)

In client-server you only see the Konami relay, never the opponent. You and the server each send one numbered packet per
tick, at the same fixed rate. The tool compares the two counters and reports how far the clocks have moved apart since
the best moment of the match — surfaced as **input delay**, since that divergence is what lands on your inputs. A step
means one side's clock paused and the other's did not.

- Reported per minute as **`input delay — floor F ms · peak P ms`**: the lowest and highest level that minute.
- A sustained move is coalesced into a single **`input delay change: +N ms → now C ms`** event, so a continuous climb
  is one line, not a stream of them. (It fires on a reversal of ~30 ms or once the value settles.)
- Quantised to slots, so it moves in ~18–19 ms steps.
- Reported only while the decoded sequence advances at the expected rate; otherwise it is hidden rather than guessed.
- The overlay shows **both send clocks** (`clocks  you +N ms   server +M ms`): how far each side's send clock is
  *currently* deviating from its own steady rate (a fast EMA minus a slow EMA of its slip), not a running total since
  kickoff. A clock that is tracking the fixed rate reads near 0 in calm play — even after a long match — and reads high
  only while it is actively moving (a pause, a stall, a ratchet step); when it settles at the new rate it falls back
  toward 0. This is deliberately a live movement gauge: `clock drift` above is the accumulated divergence, the clocks
  line is the instantaneous rate of change behind it.
- **The same clocks line appears in peer-to-peer**, labelled `clocks  you +N ms   opp +M ms`. There is no relay clock in
  P2P, so each side is derived from the game sequence instead: `you` from your own outbound sequence vs your transmit
  clock (clean — no network delay in your own send timestamps), `opp` from the opponent's inbound sequence vs arrival
  (EMA-smoothed, so a delivery hold shows as a transient spike rather than a permanent offset). Because each peer's
  sequence advances with its simulation tick, a client that falls behind in simulation time emits sequence slower than
  wall-clock, and this line surfaces it — the direct P2P analogue of client-server clock drift. The fast−slow gauge
  cancels the benign crystal skew between two PCs (the slow EMA tracks it out) and shows only the stepped,
  one-directional slip that network manipulation produces.
- Each change line is labelled with **which clock moved** (compared with the previous step) and **what was happening** —
  during a pause, at a sync window, or in open play. These are observations of timing, not statements of cause: a step in
  open play with nothing near it is the one to look at, but the tool does not claim to know who caused it.

**What it does not show.** It is not a measurement of when your inputs reach the server or are applied. Versions up to
0.1.0 called it "input delay", on the reading that one of the counters was the server's acknowledgement of your uploads.
That was wrong: the field repeats the server's own counter (see [PROTOCOL.md](PROTOCOL.md)). Large drift may or may not
be felt as delay; that has not been established either way.

### Client-server: the input echo (experimental)

The input echo is the direct look at your inputs that clock drift cannot give. The size of each packet the relay sends you correlates with the size of the packet **you**
sent a short time earlier, with one sharp peak. We read that as the relay returning your own inputs, so the position of
the peak is the time from sending an input to getting it back.

- Computed from sizes and timing only, so it needs no header field and works on truncated captures.
- Every 5 s, over the last 20 s: the slow trend of both size series is removed, then they are correlated at every lag
  from 0 to 1.5 s. A reading counts only if one peak clearly dominates and the two windows before it agree. Menus,
  pauses and long dead balls carry no input activity and give no reading (`input echo --`).
- **Includes the network round trip.** Compare it with ping: a similar value means the server added little.
- Accurate to about one slot (~18.5 ms). Movement within that is phase between the two send clocks, not delay.
- **What it cannot show:** which simulation frame your input is applied to, or when it reaches your screen. A steady echo
  in a match that felt slow means the inputs arrived on time and the cause is elsewhere; it does not mean there was none.
- No signature is raised from it. In a match whose clock drift reached 741 ms the echo stayed at ~12 ms: the
  server was returning the inputs promptly the whole time.
- Control blocks (packets over 218 bytes, sent during pauses) are left out: their request-reply rhythm is not an echo.

### Peer-to-peer: input delay is the opponent's clock deviation

In peer-to-peer there is no relay and no sync-point accumulation, so input delay is read from the **opponent's send
clock**: how far their game-state stream has been pushed off schedule (their sequence vs our arrival clock), as a
fast-minus-slow EMA of the slip (`elapsed_time − seq × 18.5 ms`), re-anchored after a real pause (>250 ms gap) so a
half-time or match boundary is not read as multi-second delay. This is what a gap-steering cheat actually moves and what
the player feels, so the manipulation registers as input delay and fires `delay_change`/`clock_gap_change` even when the
raw round-trip is flat.

Our *own* send clock is tracked too (shown on the clocks line) but is deliberately kept out of input delay: it carries
our local send stutter — menus, pauses, a dropped frame rate — which spikes to several seconds and is not the opponent's
manipulation. Mixing it in (an earlier `you − opponent` gap) made input delay swing by thousands of milliseconds from
our own side; input delay is the opponent's clock alone.

The game also exchanges probe/reply packets directly with the opponent; the tool still reads the round-trip net of the
opponent's reported hold, but that is now kept only for the **spike** and **flat-round-trip** signatures, not shown as
input delay. `ping` reports the network round-trip.

A packet whose sequence stalls or jumps relative to the clock — the opponent holding frames then releasing a burst — is
the per-packet signature of this steering: a **SLIP** (`arrival_gap − seq_advance × 18.5 ms` beyond 40 ms). It is
distinct from a late inter-arrival (that is a `HOLD`), so it fires even sub-70 ms. SLIP flashes on the overlay, is
counted in the summary, and raises the `slip` hook event (coalesced to at most one per second).

## The signatures

Each signature is printed the moment it fires (`! HH:MM signature: …`) and again in the end-of-match summary under
*Network signatures observed this match (you draw the conclusion)*.

### Clock drift (client-server)

The only signature available in client-server (named "Latency inflation" up to 0.1.0). It fires when the **ping is flat**
but the **clock drift is sustained**. The match must be at least 60 s old.

"Flat ping" is judged by how close the average sits to the floor (`avg − min` small) together with low loss — *not* by
the raw max−min spread, so a single transient ping spike on an otherwise flat line does not disqualify the match. (That
distinction was a real false-negative: a 13–15 ms line with one 33 ms blip once hid a climb to 741 ms.)

Given a flat ping, any of three triggers raises it, from plainest to most sensitive:

1. **Large** — average drift ≥ 80 ms.
2. **Well above its floor** — average ≥ 30 ms and ≥ 3× the floor.
3. **Not recovering** — more rises than recoveries by at least 3, with peak ≥ 60 ms and average ≥ 30 ms.

The message gives the trigger and the numbers. It says that the clocks separated while your own connection looked clean.
It does not say why, or that anyone caused it: a participant arriving late at a sync point, a pause, or the server itself
could each do it, and one side's capture cannot tell them apart.

### Stream throttling — hold-and-release (peer-to-peer visible)

Read from inbound inter-arrival timing. The opponent's stream repeatedly **pauses** (a gap well over the ~18.5 ms
spacing — a "hold" of ~100 ms+) and then **bursts** to catch up (a run of sub-10 ms arrivals), over and over, with
little or no packet loss. Real congestion inflates round-trip and drops packets; a one-directional, metronomic
hold-then-dump on a clean round-trip is the lag-switch / throttle shape. Reported with the number of stalls and the
accumulated update holdup.

### Frame starvation (peer-to-peer visible) — a symptom, not a method

Your own client reports, via a counter in its outbound packets, that it is **not receiving the opponent's frames** —
many times, edge-counted over the match. It means your client reached a tick without the opponent's next frame ready and
stalled. It is a **symptom of either steering method** (send-fewer or send-late), not a distinct manipulation — so it
confirms your client is being starved, but not how. Read it alongside the recovery rate (see *Two ways to bend the 54 fps
window*) to tell which method caused it.

### Injected latency spikes

Input delay jumps far above the match baseline. Reported with the peak and the baseline it departed from.

### Send-rate cap

The stream you **receive** sits sustained well below the stream you **send** (see Send rate). A cap on the inbound rate
that isn't matched on the outbound side.

### Frame-rate modulation — "send fewer" (peer-to-peer visible)

The subtlest clock-steering method, and the one that survives a per-packet `SLIP`/hold-and-release filter. See *Two ways
to bend the 54 fps window* below for how it relates to hold-and-release. The opponent sends only **50–53 of the 54**
frames per 1-second window; the missing frames are **never sent** — not delayed, not dropped. Every packet that does
arrive is on time (inter-arrival under the 70 ms hold threshold), in order, with near-zero loss, and the **sequence stays
contiguous** (no missing seq numbers — the giveaway that frames weren't dropped). That ~5% deficit accrues one-sided into
the clock gap, and because the frames are simply absent there is nothing to block packet-by-packet — you'd have to block
normal, on-time packets. Reported as `Frame-rate modulation` with the held rate and the seconds below nominal; fires when
the inbound rate sits below 53/s (but above a collapse) for ≥20 s with loss under 1%.

### Two ways to bend the 54 fps window

Both of the clock-steering methods make the opponent's clock fall behind one-sided; they differ only in what happens to
the frames that don't arrive on time in a window, and the **recovery rate** tells them apart:

| | Send fewer (frame-rate modulation) | Send late (hold-and-release) |
|---|---|---|
| Frames | never sent | deferred to a later window |
| Sequence | contiguous, reduced rate | contiguous, bursty timing |
| Per-packet fingerprint | none | `HOLD` + `SLIP` (the late burst) |
| Recovery rate | **= 54/s** (gap cleared only by a resync) | **> 54/s** (backlog drains in a burst) |
| Blockable? | no | partly (the burst is anomalous) |

Frame starvation (below) is a **symptom of either**, not a third method. The one-sided clock sawtooth that results is
caught by the regulation detector regardless of which method produced it — the detector works on the *shape of the gap*,
not the packets, which is why it holds up as attackers change methods.

## Engine sync windows

Separate from the signatures, the tool reports engine **resyncs**: the stream pausing (a hold over ~70 ms) immediately
followed by a catch-up bunch (gaps collapsing under ~9 ms). That is the engine snapping a client that fell behind back
to the current moment. Detected from inbound timing, so it works in both modes; a cluster of back-to-back holds counts
once (debounced ~1.5 s). Printed live as `! … sync window - engine resync (stream paused ~N ms, then caught up)` and
tallied in the summary. Resyncs are normal engine behaviour in small numbers; a steady drumbeat of them is notable.

## Supporting measurements

- **Jitter** — the spread of inbound inter-arrival times (reported as ±ms and a 99th-percentile bound), plus a count
  of late packets and how many arrived in bursts.
- **Send rate (throughput)** — the wire byte-rate of each direction, in 1-second buckets (KB = 1024 B). The **floor**
  is the lowest non-stall second, so a sustained cap on either side's send rate is readable directly. In P2P the
  inbound is the opponent's own upload; in client-server it is the Konami relay's downstream, not the opponent.

## What each mode can and cannot see

| Technique | Peer-to-peer | Client-server |
|---|---|---|
| Input delay | **yes** (opponent's clock deviation) | not measurable; input echo shows how fast inputs come back |
| Clock drift | not measured | **yes** |
| Hold-and-release stream throttling | **yes** (opponent's packets) | relay only — usually hidden |
| Frame starvation | **yes** | hidden |
| Send-rate cap on the opponent | **yes** | hidden (you see the relay, not the opponent) |
| Download-throttle on the opponent | indirect | no known direct trace |
| Engine sync windows | yes | yes |

The reason client-server is thinner: you share a relay with the opponent and never see their leg. A throttle on the
opponent's own download never touches your wire, and no footprint of it on your side has been confirmed. And **receive-side or engine cheats leave no network signature in either mode** — a
clean stream does not prove a clean match, and the summary says so rather than implying otherwise.

## Validating the detection

Detection is only as good as the captures it is checked against. Record real traffic with `--record`, anonymize it
with `anonymize`, and replay it with `replay` (or `replay --summary` for the stable format). Captures in `fixtures/`
run as regression tests on every build; see [fixtures/README.md](../fixtures/README.md) for turning a capture into a
test. Because the counter-derived fields are undocumented, a game update can change them — a fixture is how we catch
that early.

## Clock regulation (the automated "sawtooth" / ratchet)

Most signals above are evidence you interpret; this one the tool names as a **confirmed
automated cheat**, because it is a positive signature a normal connection cannot produce.

A controller holds a one-sided timing advantage by re-injecting delay whenever the
advantage decays back toward a setpoint. It shows differently per mode, but is the same
cheat:

- **Peer-to-peer — sawtooth (on the clock gap).** Your send clock collapses toward the
  opponent's (the gap falls to a ~0–200 ms floor), sits briefly, then is thrown back up
  thousands of ms **one-sided** (opponent's clock stays flat), decays over ~30 s, and is
  topped up again the moment it re-converges. The injection refills almost exactly what
  decayed — a regulator holding a setpoint.
- **Client-server — ratchet (on the drift level).** The delay banks: the drift level is
  driven up in one-sided steps. It does move down too — it recovers at stoppages and
  fairness re-measures — but it is driven back up, netting an upward staircase. Detected
  as repeated persistent upward steps of the drift level (the re-injections), not as a
  converge→spike cycle; a downward move just lowers the plateau the next step is measured
  from.

**Indicators.** Live overlay: `⚠ NETWORK MANIPULATION: N instances, ~Ts intervals` (cycle
count + median cadence), on its own line, plus a `MANIP` flash on each new instance. Summary:
a `Clock regulation (one-sided sawtooth|ratchet)` evidence line, plus — only past a strict
bar (enough one-sided cycles, consistently on one side) — a `⚠ CONFIRMED automated network
manipulation` call-out. The moment it confirms it also raises the `network_manipulation` hook
event. Benign network trouble and engine resyncs move **both** clocks and are irregular, so
they do not qualify; that asymmetry is what makes the call-out safe.
