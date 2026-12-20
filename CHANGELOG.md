# Changelog

## Unreleased

* Experimental input-delay metric for **peer-to-peer** matches, the counterpart of the client-server metric: in P2P
  there is no relay and no sync-point accumulation, so it instead measures the one-way input delay directly from the
  game's own probe/reply packets (round-trip time net of the delay the opponent reports holding), plus the health of
  the opponent's inbound stream — loss, stalls (holds), duplicates and starvation signals. Shown once a minute, in the
  live status line, the end-of-match summary and the overlay; the same two `matchlogs.csv` columns are reused. It also
  raises a `one-sided loss … round-trip flat` alert, the signature of a deliberate inbound drop (lag switch) rather
  than real congestion. Self-disables if the packet rate does not look like a live P2P match. Not yet validated against
  a recorded real P2P capture — confirm on a `--record`ed PvP match.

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
