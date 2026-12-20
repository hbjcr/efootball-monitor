#!/usr/bin/env python3
"""ef_relay_inspect.py - victim-side inspection of an eFootball CLIENT-SERVER match (udp/5735 relay).

Decodes the obfuscated header counters (static 16-bit XOR masks, values count DOWN since Nov 27 2026:
true = 0xFFFF - (raw ^ mask)):
  upload   seq  bytes 20-21 mask 0x0134   ack (of server seq) bytes 10-11 mask 0x3F40 (low 3 bits unreliable)
  download seq  bytes  9-10 mask 0x113f   ack (of client seq) bytes 19-20 mask 0x2480 (low 2 bits unreliable)

Reports: loss/duplicates/reordering both ways, rate, server stalls and the ~120 s engine sync cycle,
server-ack offset steps (how late the server confirms your frames; steps only at sync events in every
match so far), send-schedule shifts of both streams, hold+release bursts on the downstream, in-play
size asymmetry, ICMP RTT to the server if pings are in the capture.
Optional second capture of the same match from another vantage point (--pc) -> per-packet LAN/PC hop check.

Usage: python3 -I ef_relay_inspect.py router.pcap [--pc pc.pcap] [--me 10.0.0.30]
Classic pcap, Ethernet/SLL/raw IPv4. No dependencies.
"""
import struct, sys, argparse, bisect, itertools, statistics as st, time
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
            if len(ip) < 20 or ip[0] >> 4 != 4: continue
            ihl = (ip[0] & 15) * 4
            src = '.'.join(map(str, ip[12:16])); dst = '.'.join(map(str, ip[16:20]))
            iplen = struct.unpack('>H', ip[2:4])[0]
            ts = s + us / (1e9 if nano else 1e6)
            if ip[9] == 17:
                sp, dp = struct.unpack('>HH', ip[ihl:ihl + 4])
                yield ts, 'udp', src, sp, dst, dp, iplen, ip[ihl + 8:]
            elif ip[9] == 1:
                yield ts, 'icmp', src, 0, dst, 0, iplen, ip[ihl:]

def unwrap(v):
    out, base, last = [], 0, None
    for x in v:
        if last is not None and x < last and last - x > 30000: base += 65536
        if last is not None and x > last and x - last > 30000: base -= 65536
        out.append(x + base); last = x
    return out

def dec(p, o, m): return 0xFFFF - (int.from_bytes(p[o:o + 2], 'big') ^ m)

def load(path, me=None):
    pk = list(read_pcap(path))
    c = Counter((s, d) for _, pr, s, sp, d, dp, _, _ in pk if pr == 'udp' and (sp == 5735 or dp == 5735))
    if not c: sys.exit(f'{path}: no udp/5735 relay traffic (P2P match? use ef_p2p_inspect.py)')
    (a, b), _ = c.most_common(1)[0]
    srv = a if any(sp == 5735 and s == a for _, pr, s, sp, *_ in pk if pr == 'udp') else b
    me = me or (b if srv == a else a)
    up = [(t, p, l) for t, pr, s, sp, d, dp, l, p in pk if pr == 'udp' and s == me and d == srv and len(p) >= 22]
    dn = [(t, p, l) for t, pr, s, sp, d, dp, l, p in pk if pr == 'udp' and s == srv and d == me and len(p) >= 21]
    ic = [(t, s, d, p) for t, pr, s, sp, d, dp, l, p in pk if pr == 'icmp' and srv in (s, d)]
    return me, srv, up, dn, ic

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pcap'); ap.add_argument('--pc'); ap.add_argument('--me')
    a = ap.parse_args()
    me, srv, up, dn, ic = load(a.pcap, a.me)
    T0 = up[0][0]
    hm = lambda t: time.strftime('%H:%M:%S', time.localtime(T0 + t))
    us = unwrap([dec(p, 20, 0x0134) for _, p, _ in up]); ua = unwrap([dec(p, 10, 0x3F40) for _, p, _ in up])
    ds = unwrap([dec(p, 9, 0x113f) for _, p, _ in dn]); da = unwrap([dec(p, 19, 0x2480) for _, p, _ in dn])
    ut = [t - T0 for t, _, _ in up]; dt = [t - T0 for t, _, _ in dn]
    ul = [l for *_, l in up]; dl = [l for *_, l in dn]
    print(f'me {me}  server {srv}:5735  up {len(up)}  down {len(dn)}  span {dt[-1]:.0f} s  start {hm(0)} (local time of this machine)')

    for nm, s in (('upload', us), ('download', ds)):
        ss = sorted(set(s)); lone = {ss[0]} if len(ss) > 1 and ss[1] - ss[0] > 50 else set()
        s2 = [x for x in s if x not in lone]          # one handshake packet carries seq 32768
        u = set(s2)
        print(f'{nm}: missing {max(s2)-min(s2)+1-len(u)}, duplicates {len(s2)-len(u)}, '
              f'reordered {sum(1 for i in range(1,len(s2)) if s2[i]<s2[i-1])}')

    # phases from upload size (in-play median > ~140 B)
    sec = defaultdict(list)
    for t, l in zip(ut, ul): sec[int(t)].append(l)
    play = {k for k, v in sec.items() if st.median(v) >= 150}
    inplay = lambda t: int(t) in play and int(t) - 3 in play and int(t) + 3 in play
    print(f'in-play seconds (size-based): {len(play)}')

    # downstream stalls and the sync cycle
    stalls = [(dt[i - 1], (dt[i] - dt[i - 1]) * 1000) for i in range(1, len(dt)) if dt[i] - dt[i - 1] > 0.040 and dt[i] > 5]
    ev = []
    for t, g in stalls:
        if ev and t - ev[-1][1] < 2: ev[-1][1] = t; ev[-1][2] = max(ev[-1][2], g); ev[-1][3] += 1
        else: ev.append([t, t, g, 1])
    print(f'\nserver stall events (downstream gaps >40 ms, merged within 2 s): {len(ev)}')
    for e in ev:
        n_exp = int(round((e[1] - e[0] + 0.3) * 54)); n = sum(1 for x in dt if e[0] - 0.05 <= x <= e[1] + 0.25)
        print(f'  {e[0]:7.1f} s {hm(e[0])}  gaps {e[3]:2d}  max {e[2]:4.0f} ms  span {1000*(e[1]-e[0]):4.0f} ms')
    evp = [e for e in ev if inplay(e[0]) or inplay(e[0] + 3)]
    if len(evp) >= 3:
        per = [evp[i + 1][0] - evp[i][0] for i in range(len(evp) - 1)]
        k = [round(p / 120.6) for p in per]
        if all(x >= 1 for x in k):
            est = [p / x for p, x in zip(per, k)]
            print(f'  spacing / nearest multiple of ~120.6 s: {[round(x,1) for x in est]} '
                  f'-> {"ENGINE SYNC CYCLE" if max(abs(x-120.6) for x in est) < 2 else "not periodic"}')

    # server-ack offset (server's ack of my seq minus my latest seq sent), 2 s medians, steps >= 2 counts
    usm = list(itertools.accumulate(us, max))
    so = defaultdict(list)
    for t, x in zip(dt, da):
        i = bisect.bisect_right(ut, t) - 1
        if i >= 0: so[int(t // 2) * 2].append(x - usm[i])
    so = {k: st.median(v) for k, v in so.items()}
    ks = sorted(so); steps = []
    for i in range(3, len(ks) - 3):
        b = st.median(so[ks[j]] for j in range(i - 3, i)); c = st.median(so[ks[j]] for j in range(i, i + 3))
        if abs(c - b) >= 2 and ks[i] > 40:
            if steps and ks[i] - steps[-1][0] <= 6:
                if abs(c - b) > abs(steps[-1][1]): steps[-1] = (ks[i], c - b)
            else: steps.append((ks[i], c - b))
    ip_ks = [k for k in ks if inplay(k)]
    if ip_ks:
        tot = so[ip_ks[-1]] - so[ip_ks[0]]
        print(f'\nserver-ack offset: {tot:+.1f} counts from {ip_ks[0]} s to {ip_ks[-1]} s '
              f'({abs(tot)/(ip_ks[-1]-ip_ks[0]):.3f}/s; earlier matches 0.028-0.035/s). Steps (negative = your frames confirmed later):')
        print('  ' + '  '.join(f'{k}s {v:+.1f}' for k, v in steps))

    # send-schedule shifts (phase vs 54.000 pkt/s; a step = that sender's clock paused / slowed)
    for nm, T, S in (('upload (your client)', ut, us), ('download (server)', dt, ds)):
        ph = defaultdict(list)
        for t, s in zip(T, S):
            if t > 40: ph[int(t)].append((t - s / 54.0) * 1000)
        med = {k: st.median(v) for k, v in ph.items()}; kk = sorted(med); out = []
        for i in range(3, len(kk) - 4):
            b = st.median(med[kk[j]] for j in range(i - 3, i)); c = st.median(med[kk[j]] for j in range(i + 1, i + 4))
            if abs(c - b) > 25:
                if out and kk[i] - out[-1][0] <= 4:
                    if abs(c - b) > abs(out[-1][1]): out[-1] = (kk[i], c - b)
                else: out.append((kk[i], c - b))
        print(f'{nm} schedule shifts >25 ms: ' + ('  '.join(f'{k}s {v:+.0f}ms' for k, v in out) or 'none'))

    # hold+release on the downstream (gap >30 ms then a packet <5 ms later)
    hr = [(dt[i - 1], (dt[i] - dt[i - 1]) * 1000) for i in range(1, len(dt) - 1)
          if inplay(dt[i]) and dt[i] - dt[i - 1] > 0.030 and dt[i + 1] - dt[i] < 0.005]
    syncs = [e[0] for e in ev]
    off = [(round(t, 1), round(g)) for t, g in hr if all(abs(t - s) > 3 for s in syncs)]
    print(f'\ndownstream hold+release bursts in play: {len(hr)} ({len(hr)-len(off)} at sync events); '
          f'outside sync events: {off if off else "none"}')
    print('  (per-client-resync prediction: dip-then-burst every few seconds aligned with his possession)')

    # size asymmetry in play
    bu, bd = defaultdict(list), defaultdict(list)
    for t, l in zip(ut, ul):
        if inplay(t): bu[int(t)].append(l)
    for t, l in zip(dt, dl):
        if inplay(t): bd[int(t)].append(l)
    kk = [k for k in bu if k in bd]
    if kk:
        diff = [st.mean(bd[k]) - st.mean(bu[k]) for k in kk]
        print(f'in-play mean size down {st.mean(l for t,l in zip(dt,dl) if inplay(t)):.1f} B, up '
              f'{st.mean(l for t,l in zip(ut,ul) if inplay(t)):.1f} B, down-up {st.mean(diff):+.1f} (sd {st.pstdev(diff):.1f}); '
              f'Nov 13 suspected +11.4 (sd 6.8), clean -3.2 (sd 2.6)')

    # ICMP RTT
    req, rtt = {}, []
    for t, s, d, p in ic:
        if len(p) < 8: continue
        if p[0] == 8 and d == srv: req[p[4:8]] = t
        elif p[0] == 0 and s == srv and p[4:8] in req: rtt.append((p[4:8], (t - req[p[4:8]]) * 1000))
    if rtt:
        r = sorted(x for _, x in rtt)
        print(f'ICMP RTT to server: n {len(r)}, median {st.median(r):.1f} ms, p95 {r[int(.95*len(r))]:.1f}, max {r[-1]:.1f}')

    if a.pc:
        _, _, up2, dn2, _ = load(a.pc, me)
        for nm, A, B, oa, ma, ob in (('down', dn, dn2, 9, 0x113f, 9), ('up', up, up2, 20, 0x0134, 20)):
            ra = dict(zip(unwrap([dec(p, oa, ma) for _, p, _ in A]), (t for t, _, _ in A)))
            rb = dict(zip(unwrap([dec(p, oa, ma) for _, p, _ in B]), (t for t, _, _ in B)))
            com = sorted(set(ra) & set(rb))
            dd = [((ra[s] - T0), (rb[s] - ra[s]) * 1000) for s in com]
            w = defaultdict(list)
            for t, x in dd: w[int(t // 10)].append(x)
            mn = {k: min(v) for k, v in w.items()}
            res = sorted(x - mn[int(t // 10)] for t, x in dd)
            print(f'two-vantage {nm}: common {len(com)}, only in main {len(set(ra)-set(rb))}, only in --pc {len(set(rb)-set(ra))}, '
                  f'hop jitter p99 {res[int(.99*len(res))]:.2f} ms, max {res[-1]:.1f} ms')

if __name__ == '__main__':
    main()
