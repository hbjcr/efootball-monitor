#!/usr/bin/env python3
"""ef_p2p_inspect.py - victim-side inspection of an eFootball P2P match (Quick Match / 1v1 room).

Decodes the plaintext parts of the P2P game stream found in the 2026-12-19 capture:
  bytes 0-1  type (0000 game, 080c/090c = peer ping request/response, STUN-framed, cookie 2112a442)
  bytes 2-3  16-bit sequence, +1 per packet, 54.000 pkt/s in steady state
  byte  4    flags: 0x80 = timing probe, 0x40 = probe reply (bytes 7-8 echo probed seq,
             bytes 9-10 = responder's hold time in ms), 0xc0 = both
  byte  5    starvation counter: 100 ms units since the sender last got a frame from the peer
             (0 = fine; 1 after ~100 ms; 0x0b after ~1.1 s)
  payload size grows ~4-7 B per unacknowledged input frame (redundant inputs, acks piggybacked)
Peer pings (080c/090c) carry each player's numeric ID in attribute 0x9090.
Backend: DTLS to a Google Cloud host; a variable-size report every 5 s whose reply waits for the
opponent's matching report.

Usage: python3 -I ef_p2p_inspect.py match.pcap [--peer IP]
Linktypes: Ethernet(1), raw IP(12/101/228), Linux SLL(113). No dependencies.
"""
import struct, sys, argparse, statistics as st
from collections import defaultdict, Counter

def read_pcap(path):
    with open(path, 'rb') as f:
        gh = f.read(24)
        magic = struct.unpack('<I', gh[:4])[0]
        if magic in (0xa1b2c3d4, 0xa1b23c4d): e = '<'
        elif magic in (0xd4c3b2a1, 0x4d3cb2a1): e = '>'
        else: sys.exit('not a classic pcap (convert pcapng: editcap -F pcap in out)')
        nano = magic in (0xa1b23c4d, 0x4d3cb2a1)
        link = struct.unpack(e + 'I', gh[20:24])[0]
        off0 = {1: 14, 113: 16, 101: 0, 228: 0, 12: 0}.get(link)
        if off0 is None: sys.exit(f'unsupported linktype {link}')
        while True:
            h = f.read(16)
            if len(h) < 16: return
            s, us, incl, _ = struct.unpack(e + 'IIII', h)
            d = f.read(incl)
            off = 18 if (link == 1 and d[12:14] == b'\x81\x00') else off0
            ip = d[off:]
            if len(ip) < 28 or ip[0] >> 4 != 4 or ip[9] != 17: continue
            ihl = (ip[0] & 15) * 4
            yield (s + us / (1e9 if nano else 1e6), '.'.join(map(str, ip[12:16])), '.'.join(map(str, ip[16:20])),
                   struct.unpack('>HH', ip[ihl:ihl + 4]), ip[8], ip[ihl + 8:])

def unwrap(vals):
    out, base, last = [], 0, None
    for v in vals:
        if last is not None and v < last and last - v > 30000: base += 65536
        out.append(v + base); last = v
    return out

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pcap'); ap.add_argument('--peer')
    a = ap.parse_args()
    pk = list(read_pcap(a.pcap))
    if not pk: sys.exit('no UDP')
    T0 = pk[0][0]
    game = defaultdict(int)
    for ts, src, dst, ports, ttl, p in pk:
        if len(p) >= 6 and p[:2] == b'\0\0': game[(src, dst)] += 1
    seen = Counter()
    for ts, src, dst, ports, ttl, p in pk: seen[src] += 1; seen[dst] += 1
    if a.peer:
        peer = a.peer; me = next(d for (s, d) in game if s == peer)
    else:
        me = seen.most_common(1)[0][0]
        peer = max((k for k in game if k[1] == me), key=game.get)[0]
    IN = [(ts - T0, p, ttl) for ts, s, d, _, ttl, p in pk if s == peer and d == me]
    OUT = [(ts - T0, p, ttl) for ts, s, d, _, ttl, p in pk if s == me and d == peer]
    print(f'me {me}  peer {peer}  in {len(IN)}  out {len(OUT)}  span {pk[-1][0]-T0:.0f} s')
    ttl = Counter(x[2] for x in IN).most_common(1)[0][0]
    init = 64 if ttl <= 64 else 128 if ttl <= 128 else 255
    print(f'peer TTL {ttl} -> initial {init}, {128 - ttl if init == 128 else init - ttl} hops; '
          + ('Windows-type stack (PC/Xbox)' if init == 128 else 'not a stock Windows stack (PlayStation/Apple/Linux-type)'))

    # IDs from peer pings
    ids = Counter()
    for t, p, _ in IN + OUT:
        if p[:2] in (b'\x08\x0c', b'\x09\x0c'):
            i = 20
            while i + 4 <= len(p):
                at, ln = struct.unpack('>HH', p[i:i + 4])
                if at == 0x9090 and ln >= 9:
                    ids[p[i + 12:i + 4 + ln].split(b'\0')[0].decode('ascii', 'replace')] += 1
                i += 4 + ln + ((4 - ln % 4) % 4)
    if ids: print('player IDs seen in peer pings:', dict(ids))

    def gstream(S):
        g = [(t, p) for t, p, _ in S if p[:2] == b'\0\0' and len(p) >= 6]
        u = unwrap([int.from_bytes(p[2:4], 'big') for t, p in g])
        return [(t, s, p) for (t, p), s in zip(g, u)]
    gi, go = gstream(IN), gstream(OUT)
    seqs = [s for _, s, _ in gi]; uniq = set(seqs)
    print(f'peer stream: missing {seqs[-1]-seqs[0]+1-len(uniq)}, duplicates {len(seqs)-len(uniq)}, '
          f'reordered {sum(1 for i in range(1,len(seqs)) if seqs[i]<seqs[i-1])}')

    # send-schedule steps (a client waiting / hitching) and clock skew between steps
    R = 54.0
    def steps(S, w=27):
        ph = [(t, t - s / R) for t, s, _ in S if t > 90]
        out, i = [], w
        while i < len(ph) - w:
            a = st.median(y for _, y in ph[i - w:i]); b = st.median(y for _, y in ph[i:i + w])
            if 0.010 < abs(b - a) < 0.040: out.append((ph[i][0], (b - a) * 1000)); i += w
            else: i += 1
        edges = [90] + [t for t, _ in out] + [1e9]; sl = []
        for lo, hi in zip(edges, edges[1:]):
            seg = [(t, y) for t, y in ph if lo + 1 < t < hi - 1]
            if len(seg) > 500:
                n = len(seg); mt = sum(x for x, _ in seg) / n; my = sum(y for _, y in seg) / n
                sl.append(sum((x - mt) * (y - my) for x, y in seg) / sum((x - mt) ** 2 for x, _ in seg) * 1e6)
        return out, (st.median(sl) if sl else float('nan'))
    for name, S in (('his', gi), ('mine', go)):
        stp, sk = steps(S)
        tot = sum(d for _, d in stp)
        print(f'{name} send schedule: {len(stp)} steps (net {tot:+.0f} ms), drift between steps {sk:+.0f} ppm'
              + (': ' + ' '.join(f'{t:.0f}s{d:+.0f}' for t, d in stp[:25]) if stp else ''))
    print('  (a step = that client delayed its packet schedule; the engine makes the client that is ahead wait)')
    print('  (packet clock drift is NOT a speed-hack test: send rate and match clock are tied to the same PC timer)')

    # stalls: arrival gaps > 70 ms followed by a bundled burst
    stalls = []
    for i in range(1, len(gi)):
        g = gi[i][0] - gi[i - 1][0]
        if g > 0.07 and gi[i][0] > 40:
            b = 1
            while i + b < len(gi) and gi[i + b][0] - gi[i + b - 1][0] < 0.004: b += 1
            stalls.append((gi[i - 1][0], g, b, gi[i][1] - gi[i - 1][1] - 1))
    print(f'\nsilences on peer stream (>70 ms): {len(stalls)}')
    # periodic runs
    runs, cur = [], [stalls[0]] if stalls else []
    for x in stalls[1:]:
        if x[0] - cur[-1][0] < 1.5: cur.append(x)
        else: runs.append(cur); cur = [x]
    if cur: runs.append(cur)
    for r in runs:
        per = [r[i + 1][0] - r[i][0] for i in range(len(r) - 1)]
        regular = len(per) >= 3 and st.pstdev(per) < 0.05 * st.mean(per)
        desc = f'PERIODIC {st.mean(per):.3f}+-{st.pstdev(per):.3f} s (timer-driven)' if regular else 'irregular'
        lost = sum(x[3] for x in r)
        print(f'  {r[0][0]:7.1f}-{r[-1][0]:7.1f} s  n={len(r):3d}  gap {st.median(x[1] for x in r)*1000:4.0f} ms '
              f'(max {max(x[1] for x in r)*1000:.0f})  {desc}  ' + (f'{lost} pkts LOST = cut' if lost else 'lossless = held'))

    # starvation flags (byte 5 bit 0)
    for name, S in (('mine (I got nothing from him)', go), ("his (he got nothing from me)", gi)):
        eps, cur = [], None
        for t, s, p in S:
            if t < 40: continue
            if p[5]:
                if cur and t - cur[1] < 0.5: cur[1] = t; cur[2] = max(cur[2], p[5])
                else: cur = [t, t, p[5]]; eps.append(cur)
        print(f'starvation counter, {name}: {len(eps)} episodes ' +
              ', '.join(f'{a:.1f}s max {m*100}-{m*100+99} ms' for a, b, m in eps[:15]))

    # timing probes
    probes = {}
    for d, S in (('OUT', go), ('IN', gi)):
        for t, s, p in S:
            if p[4] & 0x80: probes[(d, s & 0xffff)] = t
    mine = []
    for t, s, p in gi:
        if p[4] & 0x40 and len(p) >= 11:
            e, hold = int.from_bytes(p[7:9], 'big'), int.from_bytes(p[9:11], 'big')
            if ('OUT', e) in probes: mine.append((probes[('OUT', e)], (t - probes[('OUT', e)]) * 1000, hold))
    if mine:
        net = [r - h for _, r, h in mine]
        print(f'\nin-game probe RTT (raw - his reported hold): median {st.median(net):.1f} ms, p95 '
              f'{sorted(net)[int(.95*len(net))]:.1f}, max {max(net):.1f}; his hold median {st.median(h for *_, h in mine)} ms')
        big = [(round(t, 1), round(r - h)) for t, r, h in mine if r - h > st.median(net) + 15]
        if big: print('  probes delayed >15 ms (our->him leg or his receive side if his reply arrived on time):', big)

    # size-ramp symmetry (ack staleness proxy)
    def ramps(S):
        L = [len(p) for t, s, p in S if t > 40]
        c = r = 0
        for i in range(1, len(L)):
            if 3 <= L[i] - L[i - 1] <= 9: r += 1
            else:
                if r >= 3: c += 1
                r = 0
        return c
    print(f'\nredundancy ramps (>=3 steps of +3..+9 B): mine {ramps(go)}  his {ramps(gi)}  '
          f'(strong excess on MY side with his stream on time = my inputs not reaching his game)')

if __name__ == '__main__':
    main()
