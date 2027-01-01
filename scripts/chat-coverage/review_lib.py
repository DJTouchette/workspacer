"""Shared by review_*.py: a rig on review_model.py, one result line a check."""
import sys, threading
from rig import *


class ReviewRig(Rig):
    def settle_in(self, config):
        super().settle_in(config)
        kept = ROOTS + '/opencode-plugin'   # see agents_lib.py
        if os.path.isdir(kept): shutil.copytree(kept, self.home + '/.config/opencode', dirs_exist_ok=True)

    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE + '/review_model.py', str(self.model), self.log]); time.sleep(0.5)
        return super().start(*a, **k)

    def turn_end(self, id): return (self.row(id).get('last_turn') or {})

    def pids(self, word):
        """This rig's processes with `word` in their command line."""
        want, got = ('HOME=' + self.home).encode(), []
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and word.encode() in open('/proc/%s/cmdline' % pid, 'rb').read(): got.append(int(pid))
            except OSError: pass
        return got


def until(run, wait=30, step=0.1):
    """(what `run` gave at last, seconds it took)"""
    began = time.time()
    while True:
        got = run()
        if got or time.time() - began > wait: return got, round(time.time() - began, 2)
        time.sleep(step)


FAILS = []
def check(what, ok, why=''):
    if not ok: FAILS.append(what)
    print('%-4s %-62s %s' % ('ok' if ok else 'FAIL', what, str(why)[:600].replace('\n', ' | ')), flush=True)
