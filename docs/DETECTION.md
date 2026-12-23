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
signals (arrival gaps, rates, loss) are ground truth from the capture; the counter-derived signals (input delay,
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

Input delay is the lag the netcode adds **on top of** ping — how far behind your inputs are actually being applied. It
is the single most useful number here, because the headline cheat (latency inflation) leaves ping untouched while
driving input delay up. It is measured differently in the two modes.

### Client-server: the ack-offset

In client-server you only see the Konami relay, never the opponent. Each packet carries a sequence number and an
acknowledgement of the other side's sequence. The tool tracks how far behind the server's acknowledgement of **your**
uploads is running, in slots, relative to the least-delayed moment of the match (the **floor**). That offset is the
input delay: when the engine holds your on-time inputs to wait for a late participant, the ack falls behind and the
offset grows.

- Reported per minute as **`input delay — floor F ms · peak P ms`**. The floor is the quiet baseline that minute (a
  floor that creeps up off ping is the inflation tell); the peak is the worst moment.
- A sustained move is coalesced into a single **`input delay change: +N ms → now C ms`** event, so a continuous climb
  is one line, not a stream of them. (It fires on a reversal of ~30 ms or once the value settles.)
- Quantised to slots, so it moves in ~18–19 ms steps.
- Reported only while the decoded sequence advances at the expected rate; otherwise it is hidden rather than guessed.

The ranking (when and how much it grows) is reliable; the absolute milliseconds depend on the chosen baseline and are
approximate.

### Peer-to-peer: the probe round-trip

In peer-to-peer there is no relay and no sync-point accumulation. The game exchanges probe/reply packets directly with
the opponent, and the tool reads the one-way delay from those — the round-trip net of the delay the opponent reports
holding. The per-minute `floor` is the minimum probe round-trip that minute, the `peak` the maximum. Because it is a
direct measurement, P2P input delay sits close to ping, and the cheat footprints there show up in the stream timing
(below) rather than as a big ping-vs-delay gap.

## The signatures

Each signature is printed the moment it fires (`! HH:MM signature: …`) and again in the end-of-match summary under
*Network signatures observed this match (you draw the conclusion)*.

### Latency inflation (client-server)

The headline footprint, and the only one a download-throttle leaves on your side in client-server. It fires when the
**ping is flat** but the **input delay is sustained high**. The match must be at least 60 s old.

"Flat ping" is judged by how close the average sits to the floor (`avg − min` small) together with low loss — *not* by
the raw max−min spread, so a single transient ping spike on an otherwise flat line does not disqualify the match. (That
distinction was a real false-negative: a 13–15 ms line with one 33 ms blip once hid a ratchet to 741 ms.)

Given a flat ping, any of three triggers raises it, from plainest to most sensitive:

1. **Heavy** — average input delay ≥ 80 ms.
2. **Well above its floor** — average ≥ 30 ms and ≥ 3× the floor.
3. **Ratcheting** — more rises than recoveries by at least 3, with peak ≥ 60 ms and average ≥ 30 ms (a net upward
   drift that recovers less than it climbs).

The message spells out which trigger and the numbers (`avg … ms, peak … ms, floor … ms, N rises vs M recoveries`) and
names it the **download-throttle / latency-equalisation footprint**: a cheater throttling their own download falls
behind continuously, the server equalises, and the on-time player's input delay climbs — while ping, which measures
only transit, stays clean.

### Stream throttling — hold-and-release (peer-to-peer visible)

Read from inbound inter-arrival timing. The opponent's stream repeatedly **pauses** (a gap well over the ~18.5 ms
spacing — a "hold" of ~100 ms+) and then **bursts** to catch up (a run of sub-10 ms arrivals), over and over, with
little or no packet loss. Real congestion inflates round-trip and drops packets; a one-directional, metronomic
hold-then-dump on a clean round-trip is the lag-switch / throttle shape. Reported with the number of stalls and the
accumulated lag.

### Frame starvation (peer-to-peer visible)

Your own client reports, via a counter in its outbound packets, that it is **not receiving the opponent's frames** —
many times. Edge-counted over the match. It means the opponent is withholding their outbound stream (the send-side
counterpart of a hold).

### Injected latency spikes

Input delay jumps far above the match baseline. Reported with the peak and the baseline it departed from.

### Send-rate cap

The stream you **receive** sits sustained well below the stream you **send** (see Send rate). A cap on the inbound rate
that isn't matched on the outbound side.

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
| Latency inflation (input-delay ratchet) | via probe RTT | **yes** (ack-offset) |
| Hold-and-release stream throttling | **yes** (opponent's packets) | relay only — usually hidden |
| Frame starvation | **yes** | hidden |
| Send-rate cap on the opponent | **yes** | hidden (you see the relay, not the opponent) |
| Download-throttle on the opponent | indirect | invisible except via the latency inflation it causes |
| Engine sync windows | yes | yes |

The reason client-server is thinner: you share a relay with the opponent and never see their leg. A throttle on the
opponent's own download never touches your wire; its only trace on your side is the input-delay inflation the server's
equalisation pushes onto you. And **receive-side or engine cheats leave no network signature in either mode** — a
clean stream does not prove a clean match, and the summary says so rather than implying otherwise.

## Validating the detection

Detection is only as good as the captures it is checked against. Record real traffic with `--record`, anonymize it
with `anonymize`, and replay it with `replay` (or `replay --summary` for the stable format). Captures in `fixtures/`
run as regression tests on every build; see [fixtures/README.md](../fixtures/README.md) for turning a capture into a
test. Because the counter-derived fields are undocumented, a game update can change them — a fixture is how we catch
that early.
