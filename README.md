<p align="center">
  <img src="assets/logo.svg" alt="efootball-monitor logo" width="140">
</p>

<h1 align="center">efootball-monitor</h1>

**Never trust the bars.**

Runs on **Windows and Linux**. Free and open source.

eFootball shows you five bars, and then your passes arrive half a second late. This tool watches the game's network
traffic so you can see what is actually going on: which server you got (or which opponent, in peer-to-peer), the
latency, the packet loss, the input delay, and — when something is manipulating the connection — the network
signature it leaves behind, for the whole match.

Best part: the server location and latency show up **before you accept the match**. Too far, too laggy? Decline it
and pick your next one.

## Why

The bars only give you a rough idea, once, when the match is found. They don't say where the server is, whether
you're in peer-to-peer, or what happens after kick-off — and they certainly don't tell you when something
changes while your ping stays flat. Here's what you get with the monitor instead:

| | In-game bars | efootball-monitor |
|---|---|---|
| Server / opponent location | no | cloud provider + region, or country/city |
| Client-server or peer-to-peer | no | yes |
| Know before accepting a match | no | location + latency on the accept screen |
| Latency in ms | no | at match start, then every second |
| Packet loss | no | yes, with a warning when it jumps |
| Input delay (peer-to-peer) | no | per-minute floor/peak |
| Clock drift and input echo (client-server) | no | per minute, experimental |
| Network-manipulation signatures | no | named, live and in the summary |
| During the match | no | yes, until the end |
| History | no | `matchlogs.csv` |

## Accept or decline?

When the game finds an opponent, you get a few seconds to accept or decline. The monitor beeps at that point and
shows where the match goes and the latency. Server in Tokyo at 180 ms while you're in Paris? Decline in the game and
search again.

On Windows a small always-on-top overlay window is shown by default, with just what you need:

```text
CLIENT-SERVER  ·  Google Cloud us-west2
Server: Los Angeles, USA
34.94.144.233:5735
ping 14 ms   0.0% loss   clock drift 0 ms
```

Once the match is under way the overlay also draws a live send-rate chart (see [The overlay](#the-overlay) below).

**The overlay needs eFootball in borderless windowed mode** (or windowed). In fullscreen, Windows draws the game
over every other window, so the overlay stays hidden behind it. The beep works in every mode. Hide the overlay with
`--no-overlay`.

The tool never accepts or declines anything itself, you decide in the game.

## What it does

- Detects each match and tells you if it's client-server (through a Konami relay) or peer-to-peer.
- Shows where the server is (e.g. `Tokyo, Japan`, `Johannesburg, South Africa`, from its Google Cloud or AWS region),
  or the opponent's country and city if you add the IP2Location database.
- Measures the server's response time at match start from the game's own handshake, then the latency every second
  as a small live graph, with a GOOD / OK / FAR hint to help you accept or decline.
- Computes packet loss (server/opponent to you) and prints a line when it moves by more than 4 points.
- In peer-to-peer, measures your **input delay** from the game's own probes, once a minute as a floor/peak range.
- In client-server, tracks the **clock drift** between you and the server, and the **input echo**: how fast the server
  returns your own inputs. Neither shows up in a plain ping.
- **Flags network-manipulation signatures** (input delay / send-clock drift, hold-and-release stream throttling, frame starvation,
  injected latency spikes, send-rate caps) live and in the end-of-match summary — as named, evidence-bearing
  observations, not verdicts. See [Catching manipulation](#catching-manipulation).
- Reports **engine sync windows** (the stream pausing then catching up) as they happen, with a per-match tally.
- Tracks the **send rate** (KB/s) of the stream you send and the stream you receive, per minute and as a live chart
  in the overlay.
- Beeps when a match is found, so you can leave the window minimized.
- Decodes the speed test the game runs before matchmaking: latency and loss to each Konami server it pings
  (`speed` command).
- Logs every match to `matchlogs.csv` (duration, server, latency, worst loss, input-delay or clock-drift peak). After a few evenings
  you can see which servers and times work for you.
- Small always-on-top window with the current match and a send-rate chart (Windows, on by default), or a text file
  for an OBS overlay.
- Can record a session to `.pcap`, replay it later, and anonymize it before sharing.

It only reads a copy of the traffic, like Wireshark does. It doesn't block, delay or change any packet, and doesn't
touch the game's files or memory. It is a passive observer: it can show you the footprint a manipulation leaves, but
it never sends, injects or alters anything.

## Catching manipulation

The monitor doesn't just measure the connection, it watches for the specific footprints that network manipulation
leaves on the wire. When it sees one it prints a named signature the moment it fires and again in the summary, with
the numbers behind it — and nothing more. **It never calls a match "a cheat".** You see the evidence and draw your
own conclusion; that is deliberate, so the report stays credible.

Signatures it recognises:

- **Clock drift** (client-server) — the ping stays flat while the server's clock and yours move apart and stay apart.
  It tells you something happened that wasn't your connection. It doesn't tell you what caused it, or whether you felt
  it. (Called "Latency inflation" up to 0.1.0.)
- **Stream throttling (hold-and-release)** — the inbound stream repeatedly pauses for ~100 ms+ then bursts to catch
  up, over and over, with little or no packet loss. Reported with the number of stalls and the accumulated update holdup.
- **Frame starvation** — your client reports, many times, that it is not receiving the opponent's frames (they
  withhold their outbound stream).
- **Injected latency spikes** — input delay jumps far above the match baseline.
- **Send-rate cap** — the stream you receive sits sustained well below the stream you send.

What is visible depends on the mode, and the tool says so:

- **Peer-to-peer:** you have a direct link to the opponent, so you see their actual packets. Hold-and-release,
  frame starvation and send-rate manipulation on their side are directly observable.
- **Client-server:** you only see the Konami relay, never the opponent. Manipulation on their side can
  leave no readable trace at all; the one signal available is input delay (send-clock drift). Receive-side and
  engine cheats leave no network signature in either mode — the summary states this plainly rather than implying a
  clean stream means a clean match.

How each signature and metric is actually computed — the clock drift, the input echo, the
hold-and-release timing, the sync-window detection — is documented in [docs/DETECTION.md](docs/DETECTION.md).

## Windows and Linux

The same tool runs natively on both, with the same features (only the overlay window is Windows-only).

| | Windows | Linux |
|---|---|---|
| Playing on PC | ✓ | ✓ with Proton / Steam Deck |
| Playing on PlayStation / Xbox | ✓ | ✓ |
| Overlay window | ✓ | |
| Prebuilt binary in Releases | ✓ | ✓ |

Console players: run it on any computer connected to a router or switch that can mirror the console's port (see
[Requirements](#requirements)).

## The overlay

On Windows the overlay window is shown by default (hide it with `--no-overlay`; drag it to move it, right-click to
hide it until the next match). It shows, top to bottom:

- the mode and cloud provider (`CLIENT-SERVER  ·  Google Cloud us-west2`, or `PEER-TO-PEER`);
- the server or opponent location;
- the IP and port (hidden with `--no-show-ip`);
- a stats line, on its own row: `ping N ms` (network round-trip), packet loss, `input delay N ms` (the opponent's
  send-clock deviation in P2P / the send-clock drift in C-S — the induced delay, so a clock-steering manipulation shows
  here even with a flat ping), and `update holdup N ms`;
- a **clocks** line in both modes — `clocks  you +N ms   server +M ms   (total: Z ms)` in client-server,
  `clocks  you +N ms   opp +M ms   (total: Z ms)` in peer-to-peer — showing how far each side's send clock is *currently*
  deviating from its own steady rate (fast EMA minus slow EMA), so each side reads near 0 in calm play and spikes only
  while that clock is actually moving — a live movement gauge, not a since-kickoff running total. `(total: Z ms)` is the
  net gap, `you − opp/server`, the one-sided lead/lag the two gauges net out to. In P2P `you` comes from your own outbound
  sequence vs your transmit clock and `opp` from the opponent's inbound sequence vs arrival, surfacing a client that falls
  behind in simulation time (the P2P analogue of client-server clock drift);
- `update holdup N ms` (both modes, always shown — `0 ms` when the inbound stream has no accumulated dead air) —
  dead air in the stream you receive (the opponent in P2P, the relay download in C-S): time the other side's game-state
  updates failed to arrive on schedule, in the last 15 seconds (the match-cumulative total is kept for the summary). It is
  a continuity measure, not latency and not input delay;
- a **network-manipulation indicator** — `⚠ NETWORK MANIPULATION: N instances, ~Ts intervals` — appears on its own red
  line once several one-sided sawtooth/ratchet cycles have accrued, showing the cycle count and median cadence. It flags
  an automated controller that holds a one-sided timing advantage by re-injecting delay whenever it decays toward a
  setpoint. The match summary reports the same with full evidence and, when strictly confirmed, calls it out as confirmed
  automated manipulation — the one pattern the tool names as a cheat, because a one-sided, periodic, decay≈refill cycle
  cannot come from a normal connection or an engine resync;
- a **game packets** readout, `game packets/s   received N/54   clean N/54`, left of the chart legend: how many of the 54
  game packets expected each second you received in the last one, and how many of those were clean (not a `SLIP`, a
  `HOLD`, a duplicate or out of order). Only eFootball match data is counted. A second can read 53 or 55 on a normal
  connection, and duplicates can push `received` over 54. In client-server the packets come from the Konami relay, not
  directly from the opponent. If efootball-anticheat is running on the same PC, this counts packets before it drops any;
- once the match is running, a **send-rate chart**: download and upload in KB/s over the last few minutes (1 Hz
  samples), with a speed axis (KB/s, gridlines) and a time axis (`now`, `-1m`, …). Download is a light-blue line over
  a translucent blue band; upload is a light-green line; the legend shows the live down/up values with colored chips.
- live **event flashes** — an input-delay change, a `SYNC` (engine resync), a `HOLD`/`STARVE`, a `SLIP` (a packet whose
  sequence stalled or jumped relative to the clock — the opponent holding then releasing frames, the per-packet
  gap-steering signature), a `GAP ↑`/`GAP ↓` (the clock gap stepping), a `MANIP` (a confirmed network-manipulation
  instance), a detected signature — pop up briefly as they happen.

The chart history resets at the start of each match.

## Example

```text
── Match 2 - 01:05:15 ──────────────────────────────────────
  Client-server (you and your opponent both play through this server)
  Server:   Los Angeles, USA (Google Cloud us-west2)  34.102.84.244:5735
  Ping:     33 ms   GOOD
  ! 01:06 clock drift change: +296 ms → now 296 ms  (your clock moved, during a pause)
  01:07  clock drift — floor 167 ms · peak 296 ms  ·  input echo ~13 ms (max 15)  ·  jitter ±1.3 ms  ·  you 6.98 KB/s (floor 5.95), srv 6.58 KB/s (floor 5.29)
  ! 01:08 Input delay - ping flat (~14 ms avg) but the server's clock and yours moved apart (send-clock drift), sustained high: avg 388 ms, peak 741 ms, floor 0 ms, 15 rises vs 9 recoveries. Cause and effect on play not known
  ! 01:15 sync window - engine resync (stream paused ~72 ms, then caught up)
  01:21  clock drift — floor 704 ms · peak 722 ms  ·  input echo ~12 ms (max 15)  ·  jitter ±1.0 ms  ·  you 8.33 KB/s (floor 5.95), srv 7.92 KB/s (floor 5.29)
  ...
  ping ▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁ 14 ms  min 13 avg 14 max 15  loss 0.0%  clock drift 667 ms  25:24
  Match over - 25 min 25 s - ping avg 14 ms (min 13, max 33) - worst loss 0.8% - clock drift — avg 388 ms · peak 741 ms · 15 rises · 9 recoveries (match)
  Send rate - you 8.41 KB/s avg (floor 5.95), server 7.99 KB/s avg (floor 5.29)
  Input echo ~12 ms (8-18 ms, 207 readings) - time for the server to return your inputs, ping included
  Sync windows (engine resync): 3
  Network signatures observed this match (you draw the conclusion):
    • Clock drift - ping flat but the server's clock and yours moved apart (avg 388 ms, peak 741 ms)
  Your own connection looked clean while this happened; it does not show who or what caused it.
```

(Illustrative values. In the terminal, ping values and bars are colored: green, yellow, orange, red.)

## Quick start (Windows)

1. Install [Npcap](https://npcap.com/#download) with the default options.
2. Get `efootball-monitor-windows-x64.zip` from [Releases](../../releases) and extract it.
3. Run `efootball-monitor.exe`, pick your network card, start eFootball.

The on-top overlay window is shown automatically; start with `--no-overlay` if you don't want it. The game has to be
in windowed or borderless mode: Windows doesn't draw anything over exclusive fullscreen.

To see where peer-to-peer opponents are, add the free IP2Location files (see [Installation](#installation)).

This is a community project. It is not affiliated with or endorsed by Konami.

## Requirements

- **Windows 10/11**: [Npcap](https://npcap.com/#download) (free, from the Nmap project), default options.
- **Linux**: `libpcap`, usually already there. Run with `sudo`, or once:
  `sudo setcap cap_net_raw,cap_net_admin+eip ./efootball-monitor`

On PC, run it on the machine where the game runs. Ethernet is better but Wi-Fi usually works.

On PlayStation / Xbox, the PC has to see the console's traffic. You need a router or switch with port mirroring
(copy the console's port to the PC's port). Consoles on the local network are picked up automatically.

VPNs work if they create a normal or "RAW IP" adapter (WireGuard does). Rule of thumb: if Wireshark sees the game
traffic on that adapter, so will this.

## Installation

1. Windows only: install [Npcap](https://npcap.com/#download).
2. Download the archive for your system from [Releases](../../releases) and extract it somewhere.
3. Optional: the free IP2Location LITE DB3 database, to locate peer-to-peer opponents.
   - Make a free account on <https://lite.ip2location.com>.
   - Download DB3 LITE BIN for IPv4 (`IP2LOCATION-LITE-DB3.BIN`), and the IPv6 one if you want
     (`IP2LOCATION-LITE-DB3.IPV6.BIN`).
   - Put the `.BIN` files next to the program.

   Without them, Konami servers still show their city and country (`Tokyo, Japan`, `Paris, France`...), but
   peer-to-peer opponents show up as `unknown`.

## Usage

Start the program, choose your network interface, then play as usual. Leave the window open (minimized is fine).

```text
efootball-monitor              # asks which interface to use
efootball-monitor 2            # use interface 2
efootball-monitor --list       # just list the interfaces
```

While it runs you can type:

- `speed` + Enter: speed test details (min/avg/max latency and loss per Konami server)
- `servers` + Enter: speed test servers found so far, with their addresses
- `help` + Enter: commands and colors

Options:

| Option | Default | |
|---|---|---|
| `[NUMBER]` | asks | network interface |
| `--geo-dir <DIR>` | program folder | where the IP2Location `.BIN` files are |
| `--match-log <FILE>` | `matchlogs.csv` | match history |
| `--speed-servers <FILE>` | `speedtest.txt` | speed test servers (updated automatically) |
| `--no-overlay` | overlay shown | hide the always-on-top window (Windows) |
| `--overlay-file <FILE>` | off | write the live status to a text file (OBS text source etc.) |
| `--record <FILE>` | off | also save the game traffic to a `.pcap` |
| `--max-ping <MS>` | `120` | matches at or above this ping are flagged `FAR` |
| `--no-show-ip` | IPs shown | hide IP addresses and ports (e.g. when streaming) |
| `--no-sound` | beeps on | don't beep when the input delay or clock drift increases |
| `--hook <CMD>` | off | run a command on each event (repeatable); see [Hooks](#running-a-command-on-each-event-hook) |
| `--ascii` | off | plain characters, if the ping graph shows up as boxes in an old console |

The overlay window (Windows) is on by default: drag it to move it, right-click to hide it until the next match.

## Reading the output

**When a match is found** you get a block with the match number and time, the mode, a location, and the ping
measured by the game itself at the start of the match. Watch which location it is:

- **Client-server** shows `Server:`, the Konami server you and your opponent both connect to. Your opponent's own
  location can't be seen in this mode.
- **Peer-to-peer** shows `Opponent:`, where your opponent is (needs the IP2Location files, otherwise `unknown`).

The ping comes with a hint:

- `GOOD`: under 60 ms
- `OK`: between 60 ms and the `--max-ping` limit (120 ms by default)
- `FAR - consider declining`: at or above the limit

**During the match**, one line is updated every second: a small graph of the last 30 seconds (one bar per second,
taller = slower), the current ping, the min / average / max over those 30 seconds, the packet loss, the current input
delay and the match time. Colors: green under 50 ms, yellow under 100 ms, orange under 200 ms, red above or no answer.

Above it, a line stays in the history every minute with that minute's figures, so you can scroll back through the
whole match. Each time the ping goes over `--max-ping`, `! ping spike 212 ms` is printed with the time.

In client-server, the live ping comes from our own probes to the server (TCP connect, or ping for servers on port
5735), so it can differ a bit from the game's own measurement in the header. In peer-to-peer, it comes from the
keep-alive messages the game exchanges with the opponent.

**`! packet loss x% (was y%)`** shows up when loss changes by more than 4 points. The game sends data in groups of 256
messages, so loss is counted per group, in the server/opponent → you direction.

### Input delay (peer-to-peer)

The round trip of the game's own probes to your opponent, minus the time they report holding the reply, so it normally
sits close to ping.

- **Per-minute recap:** `input delay — floor F ms · peak P ms`: the best and worst level that minute.
- **Live changes:** `! HH:MM input delay change: +N ms → now C ms` for a sustained step up (`+`) or a recovery (`−`).
- **Summary:** `input delay — avg A ms · peak P ms · N rises · M recoveries (match)`.

### Clock drift and input echo (client-server)

You and the server each send one numbered packet per tick. **Clock drift** is how far the two have moved apart since the
best moment of the match, printed in the same three forms (`clock drift — floor F ms · peak P ms`, and so on). It moves
in ~18–19 ms steps. The overlay shows the two clocks side by side (`clocks  you +N ms   server +M ms`), and each change
line says which clock moved and whether it happened during a pause, at a sync window, or in open play.

It is **not** the time your inputs take to register. Up to version 0.1.0 it was labelled "input delay", based on a
misread field; see [docs/DETECTION.md](docs/DETECTION.md#client-server-clock-drift). Whether drift is felt in the game
is not known.

**Input echo** (experimental) is the closer look at your inputs: `input echo ~N ms (max M)` is how long the server takes
to return them, ping included, accurate to about 18.5 ms. `--` means a minute without a clear reading, such as a pause.
A low echo means your inputs were coming back promptly. It can't show when the game applied them or drew the result.

All of these are estimates from undocumented traffic. The fields are not published by Konami and may break with a game
update, in which case the line simply stops appearing.

### Signatures and sync windows

When a manipulation footprint is detected, a named signature is printed the moment it fires
(`! HH:MM signature: …`) and collected in the summary under *Network signatures observed this match (you draw the
conclusion)*. See [Catching manipulation](#catching-manipulation) for the list and what each mode can and can't see.
These are observations with their supporting numbers, not verdicts.

Engine **sync windows** — the stream pausing (a >70 ms hold) then catching up in a burst — are printed as
`! HH:MM sync window - engine resync (stream paused ~N ms, then caught up)` and tallied in the summary
(`Sync windows (engine resync): N`). A cluster of back-to-back holds counts once.

### Send rate

The **send rate** of the stream you send and the stream you receive is shown per minute
(`you X KB/s (floor Y), srv/opp Z KB/s (floor W)`) and in the summary. The floor is the lowest non-stall second, so a
sustained cap on either side's send rate is readable directly. The same lines give the average **game packets per
second** received and clean, out of 54. In peer-to-peer the inbound stream is the opponent's
own upload; in client-server it's the Konami relay's downstream, not the opponent.

**End of match**: after 8 s without traffic (client-server) or 3 s (peer-to-peer) you get a summary with the ping,
loss, input delay or clock drift, send rate, sync-window count and any signatures. A match that ends within 60 s was most likely
declined or cancelled. In client-server it can also mean the game switched to TCP, which the tool can't see.

**Speed test**: before matchmaking the game pings a bunch of Konami servers. A few seconds after that, a table shows
the 10 servers with the best average ping (at most once every 2 minutes). `speed` gives the full table.

IP addresses and ports are shown by default; use `--no-show-ip` to hide them (handy when streaming).

### matchlogs.csv

One line per match longer than 90 s:

`MatchTime, IP, Port, Region, MatchMode, Provider, MatchDuration, InitialDelay(ms), MinDelay(ms), AvgDelay(ms), MaxDelay(ms), MaxLossRate, MaxInputDelay(slots), MaxInputDelay(ms)`

The two `MaxInputDelay` columns are the input-delay peak in peer-to-peer and the clock-drift peak in client-server, in
engine "slots" (one ~18.5 ms packet interval, client-server only) and in ms. The column names are unchanged so existing
logs keep working. They are blank when the metric could not be decoded.

### Running a command on each event (`--hook`)

`--hook` runs a command of yours every time the monitor detects an event, so you can log matches to a database, ship
them to Logstash/Elasticsearch, raise a notification, or trigger anything else. Repeat `--hook` to run more than one.

#### Which events fire

| `event` | when it fires | fields (besides the common ones below) |
|---|---|---|
| `match_start` | a match is detected | `initial_ping_ms` |
| `delay_change` | the input delay makes a sustained step | `metric` (always `input_delay`), `delta_ms` (signed), `current_ms`, `context` (C-S only: which clock moved and whether during a pause, at a sync window, or in open play) |
| `sync_window` | the stream paused then caught up (engine resync) | `pause_ms` |
| `loss_change` | packet loss moved by more than 4 points | `loss_pct`, `prev_pct` |
| `ping_spike` | ping crossed `--max-ping` | `ping_ms` |
| `signature` | a network-manipulation signature was detected | `kind`, `message` |
| `clock_gap_change` | the clock gap (`you − opp/server`, the overlay's `total`) stepped by ≥100 ms | `delta_ms` (signed), `total_ms` |
| `slip` | one or more SLIP packets occurred (a sequence that stalled/jumped vs the clock); coalesced to at most one per second | `total` (match SLIP count so far) |
| `network_manipulation` | clock regulation (sawtooth/ratchet) confirmed — automated one-sided manipulation | `shape` (`sawtooth` P2P / `ratchet` C-S), `cycles`, `period_ms`, `floor_ms`, `amp_ms`, `drives` (`you` or `other`) |
| `match_end` | the match ended (≥ 60 s) | `duration_s`, `ping_avg`, `ping_min`, `ping_max`, `loss_pct`, `delay_peak_ms` |

Every event also carries: `event`, `time` (HH:MM:SS), `t_us` (capture time in microseconds), `mode`
(`client-server` or `peer-peer`), `remote` (server/opponent IP) and `port`.

#### How the event reaches your command

Two ways, so use whichever suits the script:

- **stdin** — one JSON object on a single line. A full `delay_change` looks like:

  ```json
  {"event":"delay_change","time":"01:19:03","t_us":1798013551000000,"mode":"client-server","remote":"34.102.84.244","port":5735,"metric":"input_delay","delta_ms":296,"current_ms":722,"context":"server clock moved (send-clock drift), during a pause"}
  ```

- **environment variables** — every field as `EFM_<FIELD>` in upper case: `$EFM_EVENT`, `$EFM_METRIC`,
  `$EFM_DELTA_MS`, `$EFM_CURRENT_MS`, `$EFM_REMOTE`, and so on.

#### Capturing one specific event

Hooks receive *all* events; your command decides what to act on. Filter by the `event` field — by env var for a
quick test, or with `jq` on the JSON:

```sh
# env var: only react to clock-drift / input-delay steps
efootball-monitor --hook '[ "$EFM_EVENT" = delay_change ] && echo "delay $EFM_DELTA_MS ms -> $EFM_CURRENT_MS ms"'

# jq: keep only the signature events, drop the rest (note the double quotes)
efootball-monitor --hook 'jq -ec "select(.event==\"signature\")"'
```

#### Doing something with it

These are tested, copy-pasteable (bash/zsh; `jq` examples need [jq](https://jqlang.github.io/jq/)):

```sh
# 1. Print every event to the console as a compact line (jq). Outer "double",
#    inner 'single' quotes keep it simple:
efootball-monitor --hook "jq -rc '[.time,.event,.metric,.delta_ms]'"
#   -> ["01:05:48","delay_change","clock_drift",37]

# 2. Print only the delay steps, plain shell, no jq:
efootball-monitor --hook 'test "$EFM_EVENT" = delay_change && printf "%s  drift %+d ms (now %s)\n" "$EFM_TIME" "$EFM_DELTA_MS" "$EFM_CURRENT_MS"'
#   -> 01:19:03  drift +296 ms (now 722)

# 3. Append every event to a JSON-lines file for later analysis:
efootball-monitor --hook 'cat >> ~/efootball-events.jsonl'

# 4. Ship to Logstash's HTTP input:
efootball-monitor --hook 'curl -s -H "Content-Type: application/json" localhost:9600 --data-binary @-'

# 5. Desktop notification only when drift jumps up:
efootball-monitor --hook '[ "$EFM_EVENT" = delay_change ] && [ "$EFM_DELTA_MS" -gt 0 ] && notify-send "drift +$EFM_DELTA_MS ms"'
```

A hook that prints goes straight to your console, so its lines interleave with the live status line — fine for a
glance, but pipe to a file (example 3) for clean logs.

On Windows the command runs under `cmd /C`, so use its syntax (e.g. `%EFM_EVENT%` for env vars, or pipe the JSON
stdin to PowerShell).

Hooks run on a background thread with a small queue, so a slow or stuck command never blocks packet capture; if the
queue fills up, events are dropped (and the count is noted at match end). `--hook` works with `replay` too, which is
the easy way to develop and test one against a recorded capture:

```sh
efootball-monitor replay session.pcap --hook 'jq -rc "[.time,.event,.metric,.delta_ms]"'
```

## Recording and sharing a session

```text
efootball-monitor --record session.pcap                    # play normally, traffic is saved
efootball-monitor replay session.pcap                       # replay it, instantly
efootball-monitor replay session.pcap --realtime            # replay at the original speed
efootball-monitor replay session.pcap --realtime --overlay  # same, with the overlay window
efootball-monitor anonymize session.pcap session-anon.pcap  # clean it up before sharing
```

Wireshark captures (`.pcap`, `.pcapng`) work too. `replay` doesn't need Npcap, doesn't contact any server (latency
probes are skipped) and doesn't touch `matchlogs.csv` or `speedtest.txt`. `replay --summary` prints only the final
summary (the stable format used by the regression tests).

Captures are really useful: game updates can change the network messages, and real traffic is the only way to check
the detection still works. Run `anonymize` first. It replaces your IP, other players' IPs and MAC addresses, and drops
everything that isn't game traffic (DNS etc.). Konami server addresses are kept. The game packets themselves are left
as they are, so only share what you're fine sharing.

To report a problem, open an issue with the *Detection problem* template and attach the anonymized file.
[fixtures/README.md](fixtures/README.md) explains how to turn a capture into a regression test.

## Troubleshooting

**`Npcap is not installed`**: install it from <https://npcap.com/#download> and restart the program.

**`No network interfaces found`**: on Windows, reinstall Npcap. If you checked "Restrict Npcap driver's access to
Administrators only", run as administrator. On Linux, use `sudo`.

**Nothing happens when a match is found**: probably the wrong interface, try another number. It can also be a TCP
match, or port mirroring not set up (consoles).

**Latency is always `X`**: the server doesn't answer probes from your network (firewall, router). Servers on port
5735 use ping, which needs admin rights on Windows. Matches and packet loss are still detected.

**Locations show `unknown`**: put the IP2Location `.BIN` files next to the program, or use `--geo-dir`.

**Overlay not visible**: the game must be in windowed or borderless mode, not exclusive fullscreen. The overlay is
Windows-only and on by default.

**Input delay, clock drift or a signature line stopped appearing**: a game update may have changed the undocumented counters.
Record with `--record`, anonymize, and open an issue with the capture.

**Wrong mode, missed match, weird numbers**: record with `--record`, anonymize, open an issue.

## Building

Needs [Rust](https://rustup.rs) 1.84+.

```sh
cargo build --release
cargo test               # unit tests + replays every capture in fixtures/
```

On Linux install `libpcap-dev` first. On Windows, get the [Npcap SDK](https://npcap.com/#download) and
`set LIBPCAP_LIBDIR=C:\path\to\npcap-sdk\Lib\x64`.

How matches are detected: [docs/PROTOCOL.md](docs/PROTOCOL.md).
How cheats are detected: [docs/DETECTION.md](docs/DETECTION.md).
Refreshing the cloud IP lists: `python3 tools/update_cloud_ranges.py`.

## Credits

- Based on the idea of the *eFootball Network Monitor* tool from the eFootballCheaterReport channel. This is a
  separate open-source implementation.
- Can use IP2Location LITE data from <https://lite.ip2location.com> (CC BY-SA 4.0). Not included.
- Cloud IP ranges published by [Google Cloud](https://www.gstatic.com/ipranges/cloud.json) and
  [AWS](https://ip-ranges.amazonaws.com/ip-ranges.json).
- eFootball is a trademark of Konami Digital Entertainment.

License: [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), your choice.
