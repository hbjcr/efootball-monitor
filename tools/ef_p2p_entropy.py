#!/usr/bin/env python3
"""Confirm the P2P input payload is encrypted, and mine the one signal that
survives encryption: packet LENGTH (= unacked-frame depth). Look for a resync
sawtooth (sharp drop then ramp) on his stream.

Usage: python3 -I ef_p2p_entropy.py match.pcap
"""
import struct, argparse, math
from collections import Counter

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
            yield (s + us/(1e9 if nano else 1e6), '.'.join(map(str, ip[12:16])),
                   '.'.join(map(str, ip[16:20])), ip[ihl+8:])

def entropy(bs):
    if not bs: return 0.0
    c = Counter(bs); n = len(bs)
    return -sum((v/n)*math.log2(v/n) for v in c.values())

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pcap'); a = ap.parse_args()
    pk = [(t,s,d,p) for t,s,d,p in read_pcap(a.pcap) if len(p)>=8 and p[:2]==b'\0\0']
    cnt = Counter((s,d) for t,s,d,p in pk); me = cnt.most_common(1)[0][0][0]
    peer = max((d for (s,d) in cnt if s==me), key=lambda d: cnt[(me,d)])
    T0 = pk[0][0]
    for who, src, dst in (('HIS', peer, me), ('MINE', me, peer)):
        S = [(t,p) for t,s,d,p in pk if s==src and d==dst]
        # entropy of header byte 6 vs payload byte 7+ (pooled)
        hdr6 = bytes(p[6] for _,p in S[:3000])
        tail = b''.join(p[11:60] for _,p in S[:3000] if len(p)>=60)
        print(f'{who}: byte6 entropy {entropy(hdr6):.2f} b (const->~0), payload[11:] entropy {entropy(tail):.2f} b/byte (8.0 = random/encrypted)')
    # length sawtooth on HIS stream: per-packet length, find sharp drops (resync?) then ramps
    His = [(t-T0, len(p)) for t,s,d,p in pk if s==peer and d==me]
    lens = [l for _,l in His]
    print(f'\nHIS length: min {min(lens)} median {sorted(lens)[len(lens)//2]} p95 {sorted(lens)[int(.95*len(lens))]} max {max(lens)}')
    # big-packet (catch-up burst?) timeline
    thr = sorted(lens)[int(.98*len(lens))]
    big = [t for t,l in His if l>=thr]
    # cluster big packets within 1s
    clusters=[]; cur=None
    for t in big:
        if cur and t-cur[1]<1.0: cur[1]=t; cur[2]+=1
        else: cur=[t,t,1]; clusters.append(cur)
    print(f'big packets (>= p98 = {thr} B): {len(big)}, in {len(clusters)} time-clusters')
    for a0,b0,n in sorted(clusters,key=lambda c:-c[2])[:8]:
        print(f'   t+{a0:5.0f}-{b0:5.0f}s  {n} big pkts')
    # smoothed length trend (5s bins) to see depth build/reset
    import statistics as st
    binned={}
    for t,l in His: binned.setdefault(int(t//15),[]).append(l)
    print('\nHIS mean length per 15s (depth proxy; a reset = sharp drop, a ratchet = climb):')
    row=[]
    for b in sorted(binned):
        row.append(f'{b*15:3d}s:{st.mean(binned[b]):3.0f}')
    for i in range(0,len(row),8): print('  '+'  '.join(row[i:i+8]))

if __name__ == '__main__':
    main()
