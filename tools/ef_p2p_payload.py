#!/usr/bin/env python3
"""Probe the eFootball P2P game-packet PAYLOAD for simulation-level fields.

Transport is clean; this looks at content. Goal: find (a) a simulation/frame
counter beyond the bytes 2-3 packet seq, (b) a frame-level reference to the
peer's frames (the real 'ack' at sim granularity), (c) the input block layout.
These are what a server authority would audit.

Usage: python3 -I ef_p2p_payload.py match.pcap [--at SECONDS]
"""
import struct, argparse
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
            yield (s + us / (1e9 if nano else 1e6), '.'.join(map(str, ip[12:16])),
                   '.'.join(map(str, ip[16:20])), ip[ihl + 8:])

def unwrap(vals, w=65536):
    out, base, last = [], 0, None
    for v in vals:
        if last is not None and v < last and last - v > w*0.45: base += w
        out.append(v + base); last = v
    return out

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pcap'); ap.add_argument('--at', type=float, default=200)
    a = ap.parse_args()
    pk = [(t, s, d, p) for t, s, d, p in read_pcap(a.pcap) if len(p) >= 8 and p[:2] == b'\0\0']
    cnt = Counter((s, d) for t, s, d, p in pk)
    me = cnt.most_common(1)[0][0][0]
    peer = max((d for (s, d) in cnt if s == me), key=lambda d: cnt[(me, d)])
    T0 = pk[0][0]
    for who, src, dst in (('HIS (inbound)', peer, me), ('MINE (outbound)', me, dst if False else peer)):
        S = [(t, p) for t, s, d, p in pk if s == src and d == dst]
        print(f'\n========== {who}  ({len(S)} game pkts) ==========')
        lens = [len(p) for _, p in S]
        print(f'len: min {min(lens)} med {sorted(lens)[len(lens)//2]} max {max(lens)}')
        # window of consecutive packets around --at
        k0 = min(range(len(S)), key=lambda i: abs(S[i][0]-T0-a.at))
        win = S[k0:k0+400]
        # per-position behaviour over the window, up to the shortest packet
        m = min(len(p) for _, p in win)
        print(f'window @~{a.at:.0f}s, {len(win)} pkts, common prefix {m} B')
        # classify each byte position
        counters16 = []
        for off in range(0, min(m, 28)):
            vals = [p[off] for _, p in win]
            dv = len(set(vals))
            tag = 'static' if dv == 1 else ('low' if dv <= 4 else 'DYN')
            # print per-byte summary compactly
        # scan 16-bit fields (BE+LE) for a steady incrementing counter (frame clock)
        for end in ('big', 'little'):
            for off in range(0, min(m-1, 28)):
                raw = [int.from_bytes(p[off:off+2], end) for _, p in win]
                u = unwrap(raw)
                deltas = [u[i+1]-u[i] for i in range(len(u)-1)]
                if not deltas: continue
                pos = [d for d in deltas if d > 0]
                if len(pos) < 0.8*len(deltas): continue
                md = sorted(pos)[len(pos)//2]
                # steady small positive increment, not the known seq (bytes2-3 =+1)
                if 1 <= md <= 8 and (off not in (2,) ):
                    frac = sum(1 for d in deltas if 0 <= d <= md+2)/len(deltas)
                    if frac > 0.85:
                        rate = (u[-1]-u[0])/(win[-1][0]-win[0][0]) if win[-1][0]>win[0][0] else 0
                        counters16.append((off, end, md, rate, frac))
        if counters16:
            print('  candidate counters (steady increment):')
            for off, end, md, rate, frac in sorted(counters16, key=lambda x:-x[4])[:6]:
                print(f'    byte {off:2d} {("BE" if end=="big" else "LE")}: +{md}/pkt median, {rate:6.1f}/s, steady {frac*100:.0f}%')
        else:
            print('  no steady secondary counter found in first 28 B')
        # dump 5 consecutive packets (first 28 B) to eyeball structure
        print('  sample (first 28 B of 5 consecutive pkts):')
        for t, p in win[:5]:
            print('    ' + ' '.join(f'{b:02x}' for b in p[:28]) + f'   len={len(p)}')
        if who.startswith('HIS'): his_win = win
        else: mine_win = win

if __name__ == '__main__':
    main()
