#!/usr/bin/env python3
"""A terminal T whose first transcript is not there: never written (its first
input was a /clear), or cleaned up by Claude since. Under c27 it went on in x.
Does anything take its own words out of its chat, where are they then, and can
they be got back?   H_NEXT=p13|c27 first_gone.py <case>
resume-never | resume-gone | resume-alone   T and O (or T alone) ended, update, T is resumed;
  then a start with an import, `workspacer import-chats`, and a start without chats.db
live-<who>-<act>   T never wrote its first one and is open through the update
  who: idle (O is open) quits (O ended 3 s before T's /clear)
  act: close (ended) clear other (/resume into O's conversation) say (speaks, then ended, then resumed)"""
from rule import *
case = sys.argv[1]; b = NEXT
def where(f, t, when):
    rig = f.rig; L = lists(rig)['history']; at = {w: [f.N.get(i, i[:6]) for i in L if w in chat_words(rig, i)] for w in t.chat if w.startswith('ask')}
    print('  %-34s T: %s' % (when, [w for w in chat_words(rig, t.id)]), '| in:', at, '| outside:', [c.get('id', '')[:6] for c in rig.bus('sessions.outside', {})['conversations']] if b != 'x' else '', flush=True); return all(at.values())
def resume(f, t):
    w, p = t.prompt(); n = len(f.rig.requests())
    try: f.rig.launch('claude', p, resume=t.id, transport='pty')
    except Refused as e: print('  refused', str(e)[:120])
    time.sleep(9); ok = len(f.rig.requests()) > n; t.chat += ['ask-' + w, 'said-' + w] if ok else []; print('  resume:', 'answered' if ok else 'Claude did not start', f.rig.row(t.id).get('mode'))
try:
    if case.startswith('resume'):
        flow = {'never': 'first-other', 'gone': 'clear-other-idle', 'alone': 'first'}[case[7:]]; f = restore(flow, 'c27', STORE + '/%s-c27.tgz' % flow); rig = f.rig; t = [x for x in f.ss if x.label == 'T'][0]
        if case == 'resume-gone': [os.remove(p) for p in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % t.id)]
        print('files', [f.N.get(i, i[:6]) for i in rig.files()]); use(b); rig.start(); import_all(rig); time.sleep(1); where(f, t, 'updated'); resume(f, t); where(f, t, 'resumed'); rig.restart(hard=False); import_all(rig); time.sleep(1); where(f, t, 'a start, an import')
        c = rig.cli('import-chats'); print('  import-chats:', (c.stdout + c.stderr).strip()[-160:]); time.sleep(2); where(f, t, 'import-chats'); rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); ok = where(f, t, 'without chats.db')
    else:
        _, who, act = case.split('-'); f = F(case + '-' + b, 'c27'); rig = f.rig; use('c27'); rig.start(); o = f.new('O'); t = S(rig, 'tt', 'pty'); t.id = rig.launch('claude', None, transport='pty'); time.sleep(6); f.add(t, 'T')
        if who == 'quits': keys(rig, o.id, '/exit'); time.sleep(2.5)
        f.cmd(t, '/clear'); rig.kill(); use(b); rig.start(); time.sleep(3); name_all(rig, f.N); show(rig, f.N, 'updated'); where(f, t, 'updated')
        if act == 'close': f.end(t)
        if act == 'clear': f.cmd(t, '/clear')
        if act == 'other': keys(rig, t.id, '/resume ' + o.id); time.sleep(4); where(f, t, 'in O\'s conversation'); f.say(t)
        if act == 'say': f.say(t)
        time.sleep(3); name_all(rig, f.N); where(f, t, act); print('  hooks', [e for e in events(rig, f.N) if e[0] != 'O'][-4:]); f.kill(t); time.sleep(1); rig.restart(hard=False); import_all(rig); time.sleep(1); where(f, t, 'ended, a start'); resume(f, t); where(f, t, 'resumed'); rig.restart(hard=False); import_all(rig); time.sleep(1); show(rig, f.N, 'at last'); ok = where(f, t, 'a start')
    say_(ok, '%s %s: every word of T\'s is in a listed session' % (case, b))
finally: f.rig.close(); [h.quit() for h in f.hands]; shutil.rmtree(f.rig.root, ignore_errors=True)
