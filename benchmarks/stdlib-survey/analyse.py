import collections, sys
r = collections.defaultdict(dict)
sink = {}
for l in open(sys.argv[1] + '/results.tsv'):
    f = l.rstrip('\n').split('\t')
    if f[2] == 'FAILED':
        continue
    p, idx, name, n, ns, sk = f
    if p.startswith('go-'):
        g, fl = p[3:], 'go'
    else:
        g, fl = p.rsplit('.', 1)
    r[(g, name)][(fl, int(n))] = float(ns)
    sink[(g, name, fl, int(n))] = sk
out = []
for (g, name), v in r.items():
    a, b = v.get(('lin', 10)), v.get(('lin', 100000))
    ga, gb = v.get(('go', 10)), v.get(('go', 100000))
    ha, hb = v.get(('hand', 10)), v.get(('hand', 100000))
    if a is None or b is None:
        out.append((g, name, 'MISSING', v)); continue
    flags = []
    pa, pb = a / 10, b / 100000
    if ga and a / ga > 1.5: flags.append('go10 %.1fx' % (a / ga))
    if gb and b / gb > 1.5: flags.append('go %.1fx' % (b / gb))
    if ha and a / ha > 1.2: flags.append('hand10 %.1fx' % (a / ha))
    if hb and b / hb > 1.2: flags.append('hand %.1fx' % (b / hb))
    if pb > 2.5 * pa and b > 5 * a * 1 and pb > 3: flags.append('grows %.0fx' % (pb / pa))
    if flags:
        out.append((g, name, ' '.join(flags), 'lin %.3g/%.3g go %.3g/%.3g hand %.3g/%.3g ns/elem' % (pa, pb, (ga or 0) / 10, (gb or 0) / 100000, (ha or 0) / 10, (hb or 0) / 100000)))
for o in sorted(out, key=str):
    print(*o, sep=' | ')
