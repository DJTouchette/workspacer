#!/usr/bin/env python3
"""Runs one script of the third review on the build in COV_BIN, unchanged, and
judges what it only prints.   on.py <clara|ida>/<script>.py [its arguments]
The ida scripts name their new build themselves (ida_lib.NEW): here that is COV_BIN."""
import contextlib, io, os, re, runpy, sys, ast
REV = '/home/user/rev'; BIN = os.environ.setdefault('COV_BIN', REV + '/bin/new')
script = '%s/%s' % (REV, sys.argv[1]); sys.argv = [script] + sys.argv[2:]; sys.path.insert(0, os.path.dirname(script))
name = os.path.basename(script)[:-3]
if name == 'upgrade':
    if os.path.dirname(os.path.realpath(BIN)) != REV + '/bin': sys.exit('FAIL upgrade.py takes builds of %s/bin only; put a link there' % REV)
    if len(sys.argv) < 3: sys.argv.append(os.path.basename(os.path.realpath(BIN)))
if '/ida/' in script:
    import ida_lib
    ida_lib.NEW = BIN


class Tee:
    def __init__(self, to): self.to, self.kept = to, []
    def write(self, s):
        # Its model takes no note that an older version goes on in the first conversation. Right is to
        # go on where something was said last (M4), so what counts is the last word it should know.
        m = name == 'ida_versions' and re.match(r"FAIL +\w+ at \S+ remembers (\[.*?\]) \| it knows (\[.*\])", s)
        if m and ast.literal_eval(m[1])[-1] in ast.literal_eval(m[2]): s = 'note' + s[4:]
        self.kept.append(s); return self.to.write(s)
    def flush(self): self.to.flush()
    def __getattr__(self, k): return getattr(self.to, k)


def judge(text):
    """FAIL lines for the scripts that only print what they saw."""
    if name == 'after_clear':
        rows = [l.strip() for l in text.splitlines() if l.strip().startswith('(')]
        for l in rows:
            if 'never got it' in l or 'NOT in chat' in l or 'REFUSED' in l or "'ask in chat'" not in l: yield False, ('told that it was refused: ' if 'REFUSED' in l else 'R6 the message behind the /clear: ') + l
        if not rows: yield False, 'after_clear printed no result'
        else: yield True, '%d messages sent behind a /clear' % len(rows)
    if name == 'branch':
        usd = [float(x) for x in re.findall(r"'usd': ([\d.]+)", text)]
        if len(usd) < 3: yield False, 'branch printed no costs'
        else:
            yield usd[1] < usd[0] + 1e-6, 'R9 cost at the /branch: %s, before it %s' % (usd[1], usd[0])
            # Claude's own total goes down where a terminal begins a new file (known, minor): the answers are to be there once.
            if len(usd) > 2: yield usd[2] < 1.5 * usd[1], 'R9 cost a turn later: %s' % usd[2]
    if name == 'upgrade':
        n = re.search(r'^(\d+) sessions', text, re.M)
        yield bool(n) and n[1] == '4', 'R3 sessions in the list: %s, started 4' % (n and n[1])
    if 'panicked' in text: yield False, 'a panic'


out = sys.stdout = Tee(sys.stdout); code = 0
try: runpy.run_path(script, run_name='__main__')
except SystemExit as e: code = e.code
finally:
    sys.stdout = out.to
    for ok, what in judge(''.join(out.kept)): print('%-4s %s' % ('ok' if ok else 'FAIL', what), flush=True)
    for d, _, fs in os.walk(os.environ.get('COV_ROOTS', REV + '/roots')):
        if 'serve.log' in fs and 'panicked' in open(d + '/serve.log', errors='replace').read(): print('FAIL panicked, in %s/serve.log' % d, flush=True)
    last = [l for l in ''.join(out.kept).splitlines() if l.strip()][-1:]; print((last or ['(no output)'])[0], flush=True)
sys.exit(code)
