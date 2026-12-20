#!/usr/bin/env python3
"""Packet/byte-rate consistency for an eFootball P2P match.

A bandwidth (byte-rate) limiter shows as: his outbound byte-rate plateaus at a
hard ceiling, so when packets grow (more inputs) the PACKET rate drops to stay
under the cap -> negative size/rate correlation and a flat bytes-per-sec ceiling.
A clean link lets both vary freely with gameplay. OUT (my send) is the honest
baseline; IN (his send to me) is the one a cap would clip.

Usage: python3 -I ef_p2p_rate.py match.pcap
"""
import struct, sys, argparse, statistics as st
from collections import defaultdict, Counter

def read_pcap(path):
    with open(path, 'rb') as f:
        gh = f.read(24); magic = struct.unpack('<I', gh[:4])[0]
        e = '<' if magic in (0xa1b2c3d4, 0xa1b23c4d) else '>'
        nano = magic in (0xa1b23c4d, 0x4d3cb2a1)
        link = struct.unpack(e + 'I', gh[20:24])[0]
        off0 = {1: 14, 113: 16, 101: 0, 228: 0, 12: 0}.get(link)
        while True:
            h = f.read(16)
            if len(h) < 16: return
            s, us, incl, _ = struct.unpack(e + 'IIII', h); d = f.read(incl)
            off = 18 if (link == 1 and d[12:14] == b'\x81\x00') else off0
            ip = d[off:]
            if len(ip) < 28 or ip[0] >> 4 != 4 or ip[9] != 17: continue
            ihl = (ip[0] & 15) * 4
            yield (s + us / (1e9 if nano else 1e6), '.'.join(map(str, ip[12:16])),
                   '.'.join(map(str, ip[16:20])), len(ip))  # full IP length

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pcap'); a = ap.parse_args()
    pk = list(read_pcap(a.pcap))
    cnt = Counter((s, d) for _, s, d, _ in pk)
    me = cnt.most_common(1)[0][0][0]
    peer = max((d for (s, d) in cnt if s == me), key=lambda d: cnt[(me, d)])
    # keep only the two-way UDP game flow (both >1000 pkts), ignore STUN/other
    T0 = pk[0][0]; T1 = pk[-1][0]
    def series(src, dst):
        pcsec = defaultdict(int); bysec = defaultdict(int)
        for t, s, d, ln in pk:
            if s == src and d == dst:
                sec = int(t - T0); pcsec[sec] += 1; bysec[sec] += ln
        return pcsec, bysec
    out_p, out_b = series(me, peer)
    in_p, in_b = series(peer, me)
    span = int(T1 - T0)
    # drop first/last 3 s (warmup/teardown partial seconds)
    secs = [s for s in range(3, span - 2)]

    def stats(d, secs):
        v = [d.get(s, 0) for s in secs]
        v2 = sorted(v)
        n = len(v2)
        return (st.mean(v), st.pstdev(v), v2[0], v2[int(.05*n)], v2[n//2], v2[int(.95*n)], v2[-1])

    print(f'me {me}  peer {peer}  span {span}s  (per-second, 3..{span-2}s)')
    for name, pc, by in (('OUT  me->him', out_p, out_b), ('IN   him->me', in_p, in_b)):
        m, sd, lo, p5, md, p95, hi = stats(pc, secs)
        bm, bsd, blo, bp5, bmd, bp95, bhi = stats(by, secs)
        print(f'\n{name}')
        print(f'  pkt/s : mean {m:5.1f}  sd {sd:4.1f}  min {lo}  p5 {p5}  med {md}  p95 {p95}  max {hi}')
        print(f'  KB/s  : mean {bm/1024:5.1f}  sd {bsd/1024:4.2f}  min {blo/1024:.1f}  p5 {bp5/1024:.1f}  med {bmd/1024:.1f}  p95 {bp95/1024:.1f}  max {bhi/1024:.1f}')
        # ceiling test: how tightly do the top-decile byte-seconds cluster? (a cap = tight)
        topv = sorted(by.get(s, 0) for s in secs)[int(.9*len(secs)):]
        if topv:
            ceil_spread = (topv[-1] - topv[0]) / topv[-1] * 100
            print(f'  byte ceiling: top-10% seconds span {topv[0]/1024:.1f}-{topv[-1]/1024:.1f} KB/s '
                  f'({ceil_spread:.0f}% spread; a hard cap clusters tight, <~5%)')
        # size vs rate correlation this direction (cap -> negative)
        xs = [pc.get(s, 0) for s in secs]; ys = [by.get(s, 0)/max(1, pc.get(s, 0)) for s in secs]
        n = len(xs); mx = sum(xs)/n; my = sum(ys)/n
        denx = sum((x-mx)**2 for x in xs)**.5; deny = sum((y-my)**2 for y in ys)**.5
        if denx and deny:
            r = sum((x-mx)*(y-my) for x, y in zip(xs, ys))/(denx*deny)
            print(f'  rate vs avg-size correlation r={r:+.2f}  (strong - = packets shrink when rate is capped high)')

    # low-rate stretches on his upload (the Nov-12 "20-26 pkt/s" signature)
    print('\nIN low-rate seconds (his upload to me dipping below nominal ~54):')
    for thr in (50, 45, 40, 30, 25):
        c = sum(1 for s in secs if in_p.get(s, 0) < thr)
        print(f'  < {thr} pkt/s : {c} s ({c/len(secs)*100:.1f}%)')
    runs = []; cur = None
    for s in secs:
        if in_p.get(s, 0) < 45:
            if cur and s - cur[1] <= 1: cur[1] = s
            else: cur = [s, s]; runs.append(cur)
    runs = [(a0, b0) for a0, b0 in runs if b0 - a0 >= 2]
    if runs:
        print('  sustained dips (>=3s under 45 pkt/s):')
        for a0, b0 in runs[:15]:
            vals = [in_p.get(s, 0) for s in range(a0, b0+1)]
            print(f'    t+{a0}-{b0}s  rate {min(vals)}-{max(vals)} pkt/s')
    else:
        print('  none sustained')

if __name__ == '__main__':
    main()
