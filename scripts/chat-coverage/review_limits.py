#!/usr/bin/env python3
"""Turns that end at a limit or an error, and what every reader is told, in the
order it is told. Pi runs in its terminal, pi-rpc is what a supervisor gets.
  review_limits.py <pi|pi-rpc|opencode> [case...]"""
from review_lib import *

who = sys.argv[1]; provider, pty = who.split('-')[0], who == 'pi'
CASES = {
    'good': ('SAY fine-word', False),
    'length': ('SAY cut-word\nSTOP length', True),
    'filter': ('SAY cut-word\nSTOP content_filter', True),
    'error': ('FAIL 400', True),
    'once': ('FAIL 500 1\nSAY fine-word', False),
    'call': ('TOOL echo hi\nSTOPCALL length\nSAY fine-word', False),       # the call is cut, the turn goes on
    'callslow': ('TOOL echo hi\nSTOPCALL length\nLATER 40\nSAY fine-word', False),
}
cases = sys.argv[2:] or [c for c in CASES if c != 'callslow']
rig = ReviewRig('review-limits-' + '-'.join([who] + sys.argv[2:])); rpc = who.endswith('rpc')


def main():
    rig.start()
    for case in cases:
        text, bad = CASES[case]
        id = rig.launch(provider, **({'instructions': 'Be brief.'} if rpc else {})); time.sleep(1); rig.settled(id)
        seen, stop = [], threading.Event()
        def watch():
            while not stop.is_set():
                r = rig.row(id); now = (r.get('mode'), (r.get('last_turn') or {}).get('outcome'))
                if not seen or seen[-1][1:] != now: seen.append((round(time.time() - began, 1), *now))
                time.sleep(0.03)
        before = rig.turn_end(id); began = time.time(); t = threading.Thread(target=watch); t.start()
        p = rig.cli('send', id, 'case-%s\n%s' % (case, text), '--wait', timeout=100)
        waited = round(time.time() - began, 1)
        until(lambda: False, 42 if pty and case not in ('good', 'once') else 4); stop.set(); t.join()
        out = (p.stdout + p.stderr).strip().replace('\n', ' / ')
        end = rig.turn_end(id).get('outcome'); told = [s for s in seen if s[2] and s[2] != (before.get('outcome'))]
        print('   %s %s: send --wait exit %d after %ss: %s\n      row %s\n      chat %s' % (who, case, p.returncode, waited, out[:200], seen, rig.chat(id)))
        check('%s %s: the turn ends as %s' % (who, case, 'failed' if bad else 'finished'), (end not in ('finished', None)) == bad, end)
        check('%s %s: send --wait says so' % (who, case), (p.returncode != 0) == bad, 'exit %d' % p.returncode)
        check('%s %s: nobody was told otherwise before' % (who, case), len({s[2] for s in seen if s[2]}) <= 1, [s[2] for s in seen])
        # the next turn is a good one again
        p = rig.cli('send', id, 'SAY next-word', '--wait', timeout=100)
        check('%s %s: the next turn is good' % (who, case), p.returncode == 0 and rig.turn_end(id).get('outcome') == 'finished', '%s %s' % (p.returncode, rig.turn_end(id)))
        rig.end(id)
    print('%s: %d failed' % (who, len(FAILS)))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
