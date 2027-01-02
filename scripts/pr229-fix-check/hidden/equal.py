#!/usr/bin/env python3
"""Two equal messages right behind each other, and the engine goes down.   H_NEXT=e6 equal.py <stop|kill|end> <pause>"""
from keep import *
how, pause = sys.argv[1], float(sys.argv[2]); b = NEXT; f = F('equal-%s-%s-%s' % (how, sys.argv[2], b), 'c27'); rig = f.rig; env_ = rig.env; rig.env = lambda: dict(env_(), WORKSPACER_AGENT_SHIM='detach'); use(b)
def count(when):
    good = True
    for s, w in eq:
        it = item_list(rig, s.id); shown = sum(t.count('ask-' + w) for k, t, _ in it if 'user' in k); model = max([sum(t.count('ask-' + w) for c, t in r['turns'] if c == 'user') for r in rig.requests()] + [0]); file = sum(x.count('ask-' + w) for x in rig.files().values()); notes = [t[:70] for k, t, _ in it if 'ot have got' in t or 'ot get' in t or 'stopped before' in t]; ok = shown == 2 and (file == 2 or notes) and model <= 2; good &= ok
        print('  %-4s %s %s: shown %d, at the model %d, in Claude\'s file %d %s' % ('ok' if ok else 'BAD', when, s.label, shown, model, file, notes or ''), flush=True)
    return good
try:
    rig.start(); ss = [begin(f, 'tb', 'pty', False), begin(f, 'ti', 'pty', False), begin(f, 'tl', 'pty', False), begin(f, 'hb', 'stream', False), begin(f, 'hi', 'stream', False)]; eq = []
    for s in (ss[0], ss[3]): w, x = s.prompt(['WAIT 8']); rig.say(s.id, x)
    time.sleep(2)
    for s in ss: w, x = s.prompt(['fence'] + LINES if s.name == 'tl' else []); eq.append((s, w)); rig.say(s.id, x); rig.say(s.id, x)
    time.sleep(pause)
    if how == 'end': [f.kill(s) for s in ss]
    else: rig.stop() if how == 'stop' else rig.kill(); time.sleep(1); rig.start()
    time.sleep(28); count('after'); up(f); time.sleep(3); a = count('a start')
    for s in ss:
        if rig.row(s.id).get('mode') != 'stopped': w, x = s.prompt(); rig.say(s.id, x); print('  next', answered(rig, w, 20))
    time.sleep(2); count('a message on'); [f.kill(s) for s in ss]; up(f); import_all(rig); time.sleep(2); a = count('ended') and a; print('  open at last', sql(rig, 'select count(*) n from unsent') if sql(rig, "select 1 from sqlite_master where name='unsent'") else '-'); panics(rig); say_(a, 'equal messages %s %s %s' % (how, sys.argv[2], b))
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
