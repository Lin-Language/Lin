import re, sys, collections, statistics
d = collections.defaultdict(list)
tag = None
for line in open(sys.argv[1], errors='replace'):
    m = re.match(r'== (\S+) load (\S+)', line)
    if m:
        tag = m.group(1); d[(tag, 'load1')].append(float(m.group(2))); continue
    m = re.match(r'wall (\S+) (\S+) peak (\d+)', line)
    if m:
        d[(m.group(1), 'wall s')].append(float(m.group(2))); d[(m.group(1), 'peak MB')].append(int(m.group(3)) / 1024); continue
    m = re.match(r'([a-z ]+): (\d+)ms(?:, (.*))?', line)
    if m and tag:
        d[(tag, m.group(1) + ' ms')].append(int(m.group(2)))
        if m.group(3): d[(tag, m.group(1) + ' found')].append(m.group(3))
    elif tag and re.search(r'rror|anic', line):
        print(tag, line.strip())
for (t, k), v in sorted(d.items()):
    if k.endswith('found'):
        print(f'{t:16} {k:24} {sorted(set(v))}')
    else:
        print(f'{t:16} {k:24} {statistics.median(v):10.1f}  [{min(v):.1f}..{max(v):.1f}]')
