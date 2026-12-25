# How matches are recognized

This document describes the eFootball UDP traffic patterns the tool relies on. They are not documented by Konami and
may change with any game update; contributions with packet captures of new patterns are welcome (record with
`--record`, share with `anonymize`, see `fixtures/README.md`).

All message types below are the **first two bytes of the UDP payload, big endian**. Datagrams sent *from* the
standard STUN ports 3478 and 5478 are ignored. "Local" means one of the host's own addresses or any private
(RFC 1918) address, so that a console seen through port mirroring counts as local.

## Client-server matches

Both players connect to a Konami relay server (Google Cloud or AWS).

| Type | Direction | Meaning |
|---|---|---|
| `0xe660` | local → server | Pairing request. Its time is remembered while no client-server match is running. |
| `0xf088` | server → local | First answer from the server. **Match found.** Initial latency = time since the last `0xe660`. |
| `0xf188` | server → local | Relayed game data. Byte 9 is a group id; each group should contain 256 messages. |

Packet loss is computed when the group id changes: `loss = (256 − messages received in the group) / 256`. Groups
with 10 messages or fewer are ignored. The match is considered over after **8 s** without client-server messages.

During the match the tool measures the server latency once per second with a TCP connection to the server's game port
(`connect()` time; 1000 ms when it fails). Servers using port 5735 do not accept TCP and are measured with an ICMP echo.

### Clock drift (reverse-engineered)

Client-server game packets also carry obfuscated 16-bit counters behind static XOR masks. The real value counts
*down*: `value = 0xFFFF − (raw ^ mask)`.

| Counter | Direction | Bytes | Mask |
|---|---|---|---|
| Client sequence | local → server | 20–21 | `0x0134` |
| Client sequence + constant | local → server | 10–11 | `0x3F5C` |
| Server sequence | server → local (`0xf188`) | 9–10 | `0x113F` |
| Server sequence + constant | server → local (`0xf188`) | 19–20 | `0x2481` (the tool uses `0x2480`; only the lowest bit differs) |

The two "+ constant" fields were long read as each side acknowledging the other's sequence. They are not: in two full
matches (December 2026, about 146,000 packets each way) each one equals the sender's **own** sequence plus a value that
never changed during the match. No acknowledgement field is known.

Byte 9 of `0xf188` (the group id above) is the high byte of the **server** sequence, which is why it advances once
per 256 packets. The **upload** game-data message type is not fixed — its first byte varies per match — so upload
packets are identified by flow (local → the current relay server) rather than by type.

Both sides send one packet per tick, so `server counter − client counter` tells how far the two send clocks have moved
apart. It changes when one clock pauses and the other does not, typically at the engine's ~120 s sync points and around
pauses. The tool reports the gap versus the match's best level (99th percentile) in slots — one packet at the fixed
~54 pkt/s rate, `1000/54 ≈ 18.5` ms — and milliseconds. It is shown only for client-server matches, and only while
the decoded client sequence advances at roughly 54 pkt/s; otherwise the fields are assumed wrong (e.g. a game update)
and the metric self-disables. These masks and offsets are reverse-engineered and unverified by Konami.

## Peer-to-peer matches

The players talk to each other directly after a STUN-like handshake.

| Type | Direction | Meaning |
|---|---|---|
| `0x080b` | local → peer | Match request. **Match found** (peer = destination). |
| `0x090b` | peer → local | Match response. **Match found** (peer = source). |
| `0x080c` | local → peer | Keep-alive request. Bytes 8–19 are a 12-byte transaction id. |
| `0x090c` | peer → local | Keep-alive response with the same transaction id ⇒ round-trip time. |
| `0x0000` | peer → local | Game data. Byte 2 is a group id (256 messages per group). |

After 100 game-data messages from the peer, the session is considered started and the peer's address is fixed (later
`0x080b`/`0x090b` from other addresses are ignored). Packet loss is computed per group as above. The match is over
after **3 s** without peer-to-peer messages.

### Game-data layout (input delay, reverse-engineered)

Within a `0x0000` game-data packet the monitor reads the following fields to estimate input delay in P2P. These are
reverse-engineered and undocumented; treat them as best-effort. Byte 2 (the group id above) is the high byte of a
16-bit sequence at bytes 2–3.

| Field | Bytes | Meaning |
|---|---|---|
| sequence | 2–3 | +1 per packet, ~54 pkt/s (byte 2 = group id) |
| flags | 4 | `0x80` = timing probe, `0x40` = probe reply |
| starvation | 5 | 100 ms units since the sender last received a peer frame |
| echoed seq | 7–8 | (reply only) the probed sequence being answered |
| hold ms | 9–10 | (reply only) how long the responder held before replying |

Input delay = the round-trip of our outgoing probe (`0x80`) until its matching reply (`0x40`), **minus** the hold the
opponent reports in bytes 9–10 — i.e. the one-way time the opponent's frames owe to the path rather than to their own
processing. The inbound sequence (bytes 2–3, unwrapped) gives per-period loss, stalls (arrival gap > 70 ms), and
duplicates; `0x40`-less one-sided loss with a flat round-trip is flagged as a possible lag switch.

## In-game speed test

Before matchmaking the game measures its latency to many servers.

* UDP length field = 10 (2-byte payload), on server port **5521** (Google Cloud) or **10000 / 30000 / 50000** (AWS).
* local → server: request; the payload is a 16-bit request id.
* server → local: response echoing the same id.

Requests are matched with responses by (server, id); unanswered requests expire after 2 s. A summary is printed
5 s after the last speed test packet, at most once per test burst. Discovered servers are saved to `speedtest.txt`
(`ip region port`).

## Capture filter

```text
(udp and not port 123 and not port 12345 and not port 53 and not port 12346
 and not port 5353 and not port 8000 and not port 137) and not host 255.255.255.255
```

Supported link types: Ethernet (with 802.1Q/802.1ad VLAN tags), raw IP (e.g. WireGuard), Linux cooked capture
v1/v2.

## Known limitations

* TCP matches (the game's fallback when UDP fails) are not detected.
* Only IPv4 addresses are classified as Google Cloud / AWS.
