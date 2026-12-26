#!/usr/bin/env python3
"""ef_p2p_inspect.py - victim-side inspection of an eFootball P2P match."""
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

    def gstream(S):
        g = [(t, p) for t, p, _ in S if p[:2] == b'\0\0' and len(p) >= 6]
        u = unwrap([int.from_bytes(p[2:4], 'big') for t, p in g])
        return [(t, s, p) for (t, p), s in zip(g, u)]
    gi, go = gstream(IN), gstream(OUT)
    if not gi or not go: sys.exit('no game stream for that peer')
    t_lo = min(gi[0][0], go[0][0]); t_hi = max(gi[-1][0], go[-1][0])
    print(f'match window {t_lo:.0f}-{t_hi:.0f} s  ({t_hi-t_lo:.0f} s)')
    seqs = [s for _, s, _ in gi]; uniq = set(seqs)
    print(f'peer stream: missing {seqs[-1]-seqs[0]+1-len(uniq)}, duplicates {len(seqs)-len(uniq)}, '
          f'reordered {sum(1 for i in range(1,len(seqs)) if seqs[i]<seqs[i-1])}')

    R = 54.0
    def steps(S, w=27):
        ph = [(t, t - s / R) for t, s, _ in S if t > t_lo + 90]
        out, i = [], w
        while i < len(ph) - w:
            aa = st.median(y for _, y in ph[i - w:i]); b = st.median(y for _, y in ph[i:i + w])
            if 0.010 < abs(b - aa) < 0.040: out.append((ph[i][0], (b - aa) * 1000)); i += w
            else: i += 1
        return out
    for name, S in (('his', gi), ('mine', go)):
        stp = steps(S)
        tot = sum(d for _, d in stp)
        print(f'{name} send schedule: {len(stp)} steps (net {tot:+.0f} ms)'
              + (': ' + ' '.join(f'{t-t_lo:.0f}s{d:+.0f}' for t, d in stp[:30]) if stp else ''))

    # per-30s send-clock slip: wall elapsed minus seq-implied elapsed, both directions.
    # a client that falls behind emits seq slower than wall time -> slip grows.
    def slip_profile(S, label):
        pts = [(t, s) for t, s, _ in S]
        if len(pts) < 100: return
        t0, s0 = pts[0]
        rows = []
        bucket = 30.0
        edge = t0 + bucket
        seg = []
        for t, s in pts:
            seg.append((t, s))
            if t >= edge:
                if len(seg) > 10:
                    dt = seg[-1][0] - seg[0][0]
                    dsq = seg[-1][1] - seg[0][1]
                    emit = dsq / dt if dt > 0 else 0  # pkts/s this window
                    rows.append((seg[0][0] - t0, emit))
                seg = [(t, s)]
                edge += bucket
        print(f'  {label} emit rate pkts/s by 30s: ' + ' '.join(f'{r:.1f}' for _, r in rows))
    print('send/emit rate (steady = 54 pkt/s; a client getting behind emits slower):')
    slip_profile(gi, 'peer')
    slip_profile(go, 'me  ')

    # starvation byte 5
    for name, S in (('mine (I got nothing from him)', go), ("his (he got nothing from me)", gi)):
        eps, cur = [], None
        for t, s, p in S:
            if t < t_lo + 40: continue
            if p[5]:
                if cur and t - cur[1] < 0.5: cur[1] = t; cur[2] = max(cur[2], p[5])
                else: cur = [t, t, p[5]]; eps.append(cur)
        print(f'starvation counter, {name}: {len(eps)} episodes ' +
              ', '.join(f'{a-t_lo:.0f}s max {m*100}ms' for a, b, m in eps[:15]))

if __name__ == '__main__':
    main()
