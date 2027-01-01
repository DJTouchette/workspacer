#!/usr/bin/env python3
"""One agent that does not answer (here: stopped with SIGSTOP) while the engine
starts again: does the engine come up, and what of the other agents?
  apps_hung_agent.py [provider that hangs] [provider beside it]"""
import sys
from apps_lib import *

hung, other = (sys.argv[1:] + ['opencode', 'claude'][len(sys.argv) - 1:])[:2]
rig = Rig('apps-hung-' + hung)


def processes():
    """{pid: command} of the agents of this rig, without the shims."""
    out = {}
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): out[int(pid)] = open('/proc/%s/cmdline' % pid).read().replace('\0', ' ')
        except OSError: pass
    return {p: c for p, c in out.items() if 'wks-shim' not in c and 'workspacer-rust' not in c}


def main():
    rig.start()
    a, b = named(rig, hung, 'SAY answer-1-kiwi'), named(rig, other, 'SAY answer-1-kiwi')
    for id in (a, b): rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    word = {'opencode': 'opencode serve', 'acp': 'opencode acp', 'codex': 'app-server', 'claude': 'stream-json', 'pi': '/pi', 'antigravity': 'agy'}[hung]
    stopped = [p for p, c in processes().items() if word in c]
    print('   stopped:', [processes()[p][:120] for p in stopped])
    for p in stopped: os.kill(p, signal.SIGSTOP)
    rig.kill(); start = time.time()
    try: rig.start(); up = True
    except RuntimeError as e: up, why = False, str(e).strip().splitlines()[-1]
    took = time.time() - start
    check(hung, 'killed+up', 'engine starts with a hung agent', up, '' if up else '%s after %.0f s' % (why, took)); print('   took %.1f s' % took)
    if not up:
        time.sleep(2); print('   agents left:', [c[:100] for c in processes().values() if 'fake_model' not in c])
        for p in stopped:
            try: os.kill(p, signal.SIGCONT)
            except OSError: pass
        rig.start()
    check(other, 'killed+up', 'the other agent still runs', rig.row(b).get('mode') != 'stopped', str(rig.row(b).get('mode')))
    done(rig, 'apps_hung_agent')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
