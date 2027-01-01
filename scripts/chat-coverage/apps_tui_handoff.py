#!/usr/bin/env python3
"""Handoff from the terminal app of a stopped Pi or OpenCode chat: does Codex
get a brief with the chat in it?   apps_tui_handoff.py [provider...]"""
import glob, sys
from apps_lib import *

rig = Rig('apps-tui-handoff')


def main():
    up(rig)
    for p in sys.argv[1:] or ['pi', 'opencode']:
        id = named(rig, p, 'question-1-mango\nSAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi'); rig.settled(id); rig.end(id); time.sleep(1)
        tui = Tui(rig, 150, 45).start(); since = len(rig.requests())
        try:
            tui.open(row(p)); tui.keys('Space', 'H', pause=1.5); tui.type('codex', 0.4); tui.keys('Enter', pause=2)
            until(lambda: glob.glob(rig.home + '/.workspacer/handoffs/*-%s.md' % id[:8]), 20); s = tui.screen(); tui.save('tui-handoff-only-' + p)
        finally: tui.close()
        found = glob.glob(rig.home + '/.workspacer/handoffs/*-%s.md' % id[:8]); brief = open(found[-1]).read() if found else ''
        asked = until(lambda: any('gpt' in str(r.get('model')) and 'handoff' in json.dumps(r).lower() for r in rig.requests()[since:]), 30)
        check(p, 'stopped', 'tui handoff to Codex: the brief has the chat', bool(asked) and 'question-1-mango' in brief and 'answer-1-kiwi' in brief, brief[:300] + trim(s))
    done(rig, 'apps_tui_handoff')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
