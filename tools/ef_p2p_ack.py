#!/usr/bin/env python3
"""Hunt for an ack field in the eFootball P2P game packet.

Client-server gave us one-sided input delay via the server's ack-offset (how far
the server's ack of our seq lagged our current seq). This looks for the P2P
equivalent: a header field in OUT (me->peer) packets that tracks the PEER's seq
(what I've received from him), and a field in IN packets that tracks MY seq
(what he's received from me). The lag of the latter behind my current seq =
my one-sided pipeline depth.

Usage: python3 -I ef_p2p_ack.py match.pcap [--peer IP]
"""
import struct, sys, argparse
from collections import Counter

def read_pcap(path):
    with open(path, 'rb') as f:
        gh = f.read(24)
        magic = struct.unpack('<I', gh[:4])[0]
        e = '<' if magic in (0xa1b2c3d4, 0xa1b23c4d) else '>'
        nano = magic in (0xa1b23c4d, 0x4d3cb2a1)
        link = struct.unpack(e + 'I', gh[20:24])[0]
        off0 = {1: 14, 113: 16, 101: 0, 228: 0, 12: 0}.get(link)
        while True:
            h = f.read(16)
            if len(h) < 16: return
            s, us, incl, _ = struct.unpack(e + 'IIII', h)
            d = f.read(incl)
            off = 18 if (link == 1 and d[12:14] == b'\x81\x00') else off0
            ip = d[off:]
            if len(ip) < 28 or ip[0] >> 4 != 4 or ip[9] != 17: continue
            ihl = (ip[0] & 15) * 4
            yield (s + us / (1e9 if nano else 1e6), '.'.join(map(str, ip[12:16])),
                   '.'.join(map(str, ip[16:20])), ip[ihl + 8:])

def unwrap(vals):
    out, base, last = [], 0, None
    for v in vals:
        if last is not None and v < last and last - v > 30000: base += 65536
        out.append(v + base); last = v
    return out

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pcap'); ap.add_argument('--peer')
    a = ap.parse_args()
    pk = [(t, s, d, p) for t, s, d, p in read_pcap(a.pcap) if len(p) >= 6 and p[:2] == b'\0\0']
    cnt = Counter()
    for t, s, d, p in pk: cnt[(s, d)] += 1
    (msrc, _), _ = cnt.most_common(1)[0]
    me = msrc
    peer = max((d for (s, d) in cnt if s == me), key=lambda d: cnt[(me, d)])
    IN = [(t, p) for t, s, d, p in pk if s == peer and d == me]
    OUT = [(t, p) for t, s, d, p in pk if s == me and d == peer]
    print(f'me {me}  peer {peer}  IN {len(IN)}  OUT {len(OUT)}')
    seq_in = unwrap([int.from_bytes(p[2:4], 'big') for _, p in IN])
    seq_out = unwrap([int.from_bytes(p[2:4], 'big') for _, p in OUT])

    # time-align: for each OUT packet, the IN seq current at that time, and vice versa
    ti = [t for t, _ in IN]; to = [t for t, _ in OUT]
    import bisect
    def cur_seq_at(t, times, seqs):
        i = bisect.bisect_right(times, t) - 1
        return seqs[i] if i >= 0 else None

    # scan every 16-bit field (BE and LE) at offsets 6..24 for one that tracks the
    # OPPOSITE direction's current seq (an ack). Score = fraction within +-3 of a
    # consistent (seq_opposite - k) for some small lag k.
    def scan(S, seqs_self, times_self, times_opp, seqs_opp, label):
        n = len(S)
        best = []
        maxoff = min(len(p) for _, p in S[:2000]) - 2 if S else 0
        for off in range(6, min(26, maxoff + 1)):
            for end, lbl in (('big', 'BE'), ('little', 'LE')):
                raw = [int.from_bytes(p[off:off + 2], end) for _, p in S]
                # candidate ack unwrapped
                cand = unwrap(raw)
                diffs = []
                for k in range(0, n, max(1, n // 4000)):
                    t = S[k][0]
                    opp = cur_seq_at(t, times_opp, seqs_opp)
                    if opp is None: continue
                    diffs.append(cand[k] - opp)
                if len(diffs) < 50: continue
                diffs.sort()
                med = diffs[len(diffs) // 2]
                within = sum(1 for x in diffs if abs(x - med) <= 3) / len(diffs)
                spread = diffs[int(.9 * len(diffs))] - diffs[int(.1 * len(diffs))]
                best.append((within, off, lbl, med, spread))
        best.sort(reverse=True)
        print(f'\n[{label}] top fields tracking opposite-direction seq (ack candidates):')
        for within, off, lbl, med, spread in best[:5]:
            print(f'  byte {off:2d} {lbl}: {within*100:4.0f}% within +-3 of lag {med:+d}  (10-90 spread {spread})')
        return best[0] if best else None

    print('\n=== OUT packets: do they ack the PEER seq? (sanity: should track IN seq tightly) ===')
    scan(OUT, seq_out, to, ti, seq_in, 'OUT acks IN')
    print('\n=== IN packets: do they ack MY seq? (the lag here = my one-sided delay) ===')
    bestin = scan(IN, seq_in, ti, to, seq_out, 'IN acks OUT')

    # if a good IN-ack field exists, report the lag (pipeline depth) over time in ms
    if bestin and bestin[0] > 0.6:
        within, off, lbl, med, spread = bestin
        end = 'big' if lbl == 'BE' else 'little'
        ack = unwrap([int.from_bytes(p[off:off + 2], end) for _, p in IN])
        print(f'\n>>> IN ack field = byte {off} {lbl}. Pipeline depth = (my current seq) - (his ack of me), in slots @54/s:')
        T0 = IN[0][0]
        for frac in (0.0, 0.15, 0.3, 0.45, 0.6, 0.75, 0.9, 0.99):
            k = min(len(IN) - 1, int(frac * len(IN)))
            t = IN[k][0]
            mine = cur_seq_at(t, to, seq_out)
            if mine is None: continue
            depth = mine - ack[k]
            print(f'   t+{t-T0:5.0f}s  depth {depth:4d} slots  ~{depth*1000/54:5.0f} ms')
    else:
        print('\n>>> No clean per-packet ack field found. The probe/reply (0x40) may be the only ack,'
              '\n    in which case pipeline depth must come from payload-size asymmetry or send-schedule drift.')

    # payload-size asymmetry over time (ack-staleness proxy): sustained larger MY packets
    print('\n=== payload-size asymmetry (mine - his), 30s bins (sustained +ve = my inputs piling up unacked) ===')
    T0 = pk[0][0]
    import statistics as st
    bins = {}
    for t, p in IN: bins.setdefault(int((t - T0) // 30), [0, 0, 0, 0])[2] += len(p); bins[int((t - T0) // 30)][3] += 1
    for t, p in OUT: bins.setdefault(int((t - T0) // 30), [0, 0, 0, 0])[0] += len(p); bins[int((t - T0) // 30)][1] += 1
    for b in sorted(bins):
        o, no, i, ni = bins[b]
        if no and ni:
            print(f'   t+{b*30:4d}s  mine {o/no:5.1f} B  his {i/ni:5.1f} B  diff {o/no - i/ni:+5.1f} B')

if __name__ == '__main__':
    main()
