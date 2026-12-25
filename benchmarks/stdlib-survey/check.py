import os, subprocess, sys
S = os.path.abspath(sys.argv[1])
def run(exe, only=None):
    env = dict(os.environ, SURV_CHECK='1')
    if only: env['SURV_ONLY'] = str(only)
    try:
        r = subprocess.run([exe], env=env, capture_output=True, timeout=60)
        out, code = r.stdout.decode('utf8', 'replace'), r.returncode
    except subprocess.TimeoutExpired as e:
        out, code = (e.stdout or b'').decode('utf8', 'replace'), 'timeout'
    return {int(l.split()[0]): l.split() for l in out.split('\n') if ' = ' in l and l[:1].isdigit()}, code
for g in sorted(os.listdir(S + '/prog/go')):
    a, ca = run(S + '/bin/' + g + '.lin'); b, cb = run(S + '/bin/go-' + g)
    if ca or cb: print(g, 'exit', ca, cb, len(a), len(b))
    for i in b:
        if i in a and a[i] != b[i]:
            print(g, a[i][1], a[i][2], 'lin', a[i][-1][:30], 'go', b[i][-1][:30])
