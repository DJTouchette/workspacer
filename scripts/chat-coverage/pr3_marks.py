#!/usr/bin/env python3
"""What hangs on single messages of a chat: reactions, checkpoints, a page back
to one message. Made under the old build (COV_OLD) with `old`, then read in each
state by COV_BIN.   pr3_marks.py claude|codex [old]"""
import datetime, sys
import rig as R
from agents_lib import *
p = sys.argv[1]; old = 'old' in sys.argv; new = R.BIN
rig = AgentsRig('pr3-marks-' + '-'.join(sys.argv[1:])); base = None


def marks(id):
    r = rig.http('GET', '/sessions/%s/conversation?reactions=x' % id)[1]; names = {i.get('message_id'): str(i.get('text'))[:18].replace('\n', '/') for i in r['items'] if i.get('message_id')}
    cp = rig.http('GET', '/sessions/%s/checkpoints' % id)[1]
    got = (r.get('reactions') or {}).get('items') or []
    ms = lambda t: datetime.datetime.fromisoformat(re.sub(r'(\.\d{1,6})\d*', r'\1', t).replace('Z', '+00:00')).timestamp() * 1000
    def at(turn):   # the turn that began last before the card's time, as the apps place it
        said = [i for i in r['items'] if i['kind'] == 'user_message' and i.get('timestamp') and ms(i['timestamp']) <= turn['anchorAt'] + 1]
        return str(said[-1].get('text'))[-8:] if said else None
    return dict(reactions=sorted((g.get('by'), g.get('emoji'), names.get(g.get('message_id'), 'NO MESSAGE %s' % g.get('message_id'))) for g in got), turns=[(t['turn'], t['files'], at(t)) for t in cp.get('turns', [])])


def look(when):
    global base
    now = marks(id); base = base or now
    print('%-4s %-12s %s' % ('ok' if now == base else 'FAIL', when, json.dumps(now, ensure_ascii=False)[:900]), flush=True)


try:
    if old: R.BIN = os.environ.get('COV_OLD')
    rig.start(); id = rig.launch(p, 'TOOL echo a > a.txt\nSAY one-wren'); rig.has(id, 'one-wren'); rig.settled(id)
    rig.say(id, 'TOOL echo b > b.txt\nSAY two-wren'); rig.has(id, 'two-wren'); rig.settled(id); time.sleep(2)
    items = rig.items(id); answer = next(i for i in items if 'one-wren' in str(i.get('text')) and i['kind'] == 'assistant_text'); mine = next(i for i in items if i['kind'] == 'user_message')
    for by, i in (('user', answer), ('agent', mine)):
        for e in ('👍', '❤️', '✅'):
            r = rig.http('POST', '/sessions/%s/react' % id, {'by': by, 'messageId': i.get('message_id') or i.get('uuid') or '?', 'emoji': e})
            if r[0] == 200: break
        print('     react', by, str(r)[:160])
    print('    ', str(rig.http('GET', '/sessions/%s/checkpoints' % id))[:500])
    look('running'); rig.kill(); R.BIN = new; rig.start(); time.sleep(3); look('killed+up')
    rig.end(id); time.sleep(1); look('stopped'); rig.restart(); look('stopped+up')
    rig.stop(); shutil.copytree(rig.home, rig.root + '/home-kept', symlinks=True)
    for own in ('.claude/projects', '.codex/sessions'): shutil.rmtree(rig.home + '/' + own, ignore_errors=True)
    rig.start(); look('files gone'); rig.stop()
    shutil.rmtree(rig.home); shutil.copytree(rig.root + '/home-kept', rig.home, symlinks=True)
    for f in os.listdir(rig.root + '/data'):
        if f.startswith('chats.db'): os.remove(rig.root + '/data/' + f)
    rig.start(); look('imported')
finally: rig.close()
