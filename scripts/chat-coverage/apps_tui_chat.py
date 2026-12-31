#!/usr/bin/env python3
"""What the terminal app shows of each provider's chat: with the agent running,
with the app left open across `kill -9` of the engine (also in the middle of an
answer), stopped, after another restart, and in a fresh app; plus its search.
  apps_tui_chat.py [--direct] [provider...]"""
import sys
from apps_lib import *

direct = '--direct' in sys.argv
who = [a for a in sys.argv[1:] if not a.startswith('-')] or PROVIDERS
rig = Rig('apps-tui-chat-%s%s' % (who[0], '-direct' if direct else ''))
ids = {}


def ask(n, slow=''): return 'question-%d-mango\nTOOL echo $((1000+%d))-ran\n%sSAY answer-%d-kiwi' % (n, n, slow, n)


def shown(tui, provider, turns, phase):
    tui.open(row(provider))
    if phase == 'running' and turns == 1: check(provider, phase, 'tui opens the chat with words in it', 'answer-1' in tui.first, trim(tui.first))
    last = 'answer-%d-kiwi' % turns
    until(lambda: tui.screen().count(last) >= 2, 12)
    s = tui.screen()
    # Each word is in the question (as typed) and once more where it happened.
    want = [w for n in range(1, turns + 1) for w in ('question-%d-mango' % n, '%d-ran' % (1000 + n), 'answer-%d-kiwi' % n)]
    count = {w: s.count(w) for w in want}
    ok = all(c == (2 if 'answer' in w else 1) for w, c in count.items())
    at = [s.rfind(w) for w in want]
    check(provider, phase, 'tui%s chat whole, nothing twice' % (' --direct' if direct else ''), ok and at == sorted(at), '%s order %s\nengine: %s\n%s' % (count, at, rig.chat(ids[provider])[-4:], trim(s)), provider == 'antigravity')


def search(tui, phase):
    """`space /`: a word of every chat's tool output."""
    tui.home(); tui.keys('Space', '/', pause=0.4); time.sleep(4); tui.type('answer-1-kiwi', 1.0); s = tui.screen(); tui.keys('Escape')
    found = re.search(r'· (\d+) match', s)  # in the question and in the answer
    check('+'.join(who), phase, 'tui search over chats', found and int(found[1]) == 2 * len(who), trim(s))


def main():
    up(rig)
    for p in who: ids[p] = named(rig, p, ask(1))
    for p in who: rig.has(ids[p], 'answer-1-kiwi') and rig.settled(ids[p])
    tui = Tui(rig, 150, 110).start(direct)
    try:
        for p in who: shown(tui, p, 1, 'running')
        for p in who: rig.say(ids[p], ask(2))
        for p in who: rig.has(ids[p], 'answer-2-kiwi') and rig.settled(ids[p])
        for p in who: shown(tui, p, 2, 'running')
        search(tui, 'running')
        # Answers on their way when the engine dies.
        for p in who: rig.say(ids[p], ask(3, 'SLOW 6\n'))
        time.sleep(3); rig.kill(); time.sleep(1); up(rig)
        for p in who: rig.has(ids[p], 'answer-3-kiwi', 40); rig.settled(ids[p])
        check('all', 'killed+up', 'tui is connected again', tui.wait('● connected', 30))
        for p in who: shown(tui, p, 3, 'killed+up')
        for p in who: rig.say(ids[p], ask(4))
        for p in who: rig.has(ids[p], 'answer-4-kiwi') and rig.settled(ids[p])
        for p in who: shown(tui, p, 4, 'killed+up')
        for p in who: rig.end(ids[p])
        time.sleep(2)
        for p in who: shown(tui, p, 4, 'stopped')
        rig.kill(); up(rig); tui.wait('● connected', 30); time.sleep(2)
        for p in who: shown(tui, p, 4, 'stopped+up')
        search(tui, 'stopped+up')
        fresh = Tui(rig, 150, 110, name='u').start(direct)
        try:
            if 'row-' not in fresh.screen(): fresh.keys('Space', 'x', pause=1)
            for p in who: shown(fresh, p, 4, 'fresh app')
            search(fresh, 'fresh app')
        finally: fresh.close()
    finally: tui.close()
    done(rig, 'apps_tui_chat')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
