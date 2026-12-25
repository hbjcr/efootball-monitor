# tools

Standalone helper scripts. None of them are part of the `efootball-monitor`
binary — they're Python 3, dependency-free, and run directly on a capture.

Run the capture analyzers against a **classic pcap** (not pcapng — convert with
`editcap -F pcap in.pcapng out.pcap`). Pass the file as an argument and use
`-I` so the script's directory isn't searched for imports:

```
python3 -I tools/ef_p2p_inspect.py match.pcap
```

## Capture forensics

These decode the plaintext (unencrypted) parts of an eFootball match stream to
investigate suspected manipulation from one player's vantage point. The packet
payload itself is encrypted, so these work on headers, timing, sequence numbers
and packet sizes only.

| Script | What it does |
|---|---|
| `ef_p2p_inspect.py` | Overview of a peer-to-peer match: peer/TTL, player IDs, per-stream loss/dupes/reorder, send-schedule steps, silences (held vs cut), starvation, in-game probe RTT, redundancy ramps. The ground-truth decoder the Rust metrics are validated against. |
| `ef_relay_inspect.py` | The client-server (relay) equivalent: decodes the sequence counters and the ~120 s sync-point stalls behind clock drift. Its "server-ack offset" is that drift: the field is not an acknowledgement (see [PROTOCOL.md](../docs/PROTOCOL.md)). |
| `ef_p2p_ack.py` | Hunts for a per-packet ack field (the P2P analog of the relay ack-offset). Also reports payload-size asymmetry over time. |
| `ef_p2p_rate.py` | Per-second packet- and byte-rate consistency, both directions. Looks for a bandwidth-cap fingerprint (flat byte ceiling, negative size/rate correlation) and sustained low-rate dips. |
| `ef_p2p_payload.py` | Probes the game-packet payload for a simulation/frame counter and the input layout. |
| `ef_p2p_entropy.py` | Confirms the payload is encrypted (per-byte entropy) and mines the one signal that survives — packet length (= unacked-frame depth) — for a resync sawtooth. |

`--peer IP` forces which address is the opponent if auto-detection picks wrong.

## Maintenance

| Script | What it does |
|---|---|
| `update_cloud_ranges.py` | Regenerates `src/cloud_ranges.rs` from the cloud providers' public IP-range lists. |
