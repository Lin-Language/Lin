import os, subprocess, sys
S = os.path.abspath(sys.argv[1])
core = sys.argv[2]
progs = sys.argv[3:]
out = open(S + '/results.tsv', 'a')

def go(path, only=None, limit=60):
    env = dict(os.environ, LIN_BUILD_CACHE='0', GOMAXPROCS='1')
    env.pop('SURV_ONLY', None)
    if only:
        env['SURV_ONLY'] = str(only)
    try:
        r = subprocess.run(['taskset', '-c', core, path], env=env, capture_output=True, text=True, timeout=limit)
        return r.stdout, None if r.returncode == 0 else 'exit %s %s' % (r.returncode, r.stderr.strip()[-200:])
    except subprocess.TimeoutExpired as e:
        o = e.stdout or ''
        return o.decode() if isinstance(o, bytes) else o, 'timeout'

def rows(text):
    return {int(l.split()[0]): l.split() for l in text.split('\n') if l[:1].isdigit() and len(l.split()) == 6}

for p in progs:
    exe = S + '/bin/' + p
    text, err = go(exe)
    got = rows(text)
    if err:
        print(p, 'whole run:', err, 'after', len(got), flush=True)
        i, misses = (max(got) if got else 0) + 1, 0
        while misses < 6:
            t, e = go(exe, i, 25)
            r = rows(t)
            if i in r:
                got[i] = r[i]
                misses = 0
            elif e:
                print(p, 'case', i, e, flush=True)
                out.write('\t'.join([p, str(i), 'FAILED', e.replace('\n', ' ')]) + '\n')
                misses = 0 if e == 'timeout' else misses
            else:
                break
            i += 1
    for i in sorted(got):
        _, name, n, ms, reps, sink = got[i]
        out.write('\t'.join([p, str(i), name, n, '%.3f' % (1e6 * int(ms) / int(reps)), sink]) + '\n')
    out.flush()
    print(p, len(got), flush=True)
