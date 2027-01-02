#!/usr/bin/env python3
"""A chat that already lost its words under p13 (T of first-other, resumed there), then the newer
build: do they come back, by what, and in which session?   H_NEXT=f1 lost_before.py <start|nochats|open|plain>
plain: p13 also made the import after the loss. nochats: chats.db is removed before the newer build's first start.
open: the conversation that is offered as outside is opened."""
from rule import *
how = sys.argv[1]; b = NEXT; f = restore('first-other', 'c27', STORE + '/first-other-c27.tgz'); rig = f.rig; t = [x for x in f.ss if x.label == 'T'][0]
def out(): return [c.get('id', '') for c in rig.bus('sessions.outside', {})['conversations']]
def where(at):
    L = lists(rig)['history']; W = {f.N.get(i, i[:6]): chat_words(rig, i) for i in L}; print('  %-34s' % at, W, '| outside', [i[:6] for i in out()], flush=True); return [k for k, x in W.items() if 'said-tt-01x' in x]
def resume(i, **k):
    try: rig.launch('claude', 'ask-again-01x\nSAY said-again-01x', resume=i, transport='pty', **k)
    except Exception as e: print('  refused', str(e)[:200])
    time.sleep(9); print('  resumed', f.N.get(i, i[:6]), rig.row(i).get('mode'), [[words(r, q) for r, q in x['turns']] for x in rig.requests() if x['answer'].get('text') == 'said-again-01x'])
try:
    use('p13'); rig.start(); import_all(rig); time.sleep(1); where('p13'); resume(t.id); where('p13, T resumed: the loss')
    if how == 'plain': rig.restart(hard=False); import_all(rig); where('p13, a start and an import')
    rig.stop(); how == 'nochats' and rig.drop_chats(); use(b); rig.start(); time.sleep(2); where(b + ', a start'); show(rig, f.N, b)
    import_all(rig); time.sleep(1); at = where(b + ', an import'); c = rig.cli('import-chats'); print('  import-chats:', (c.stdout + c.stderr).strip()[-160:]); at = where('import-chats')
    rig.stop(); rig.drop_chats(); rig.start(); time.sleep(2); where('without chats.db'); import_all(rig); time.sleep(1); at = where('and an import')
    resume(t.id); at = where('T resumed again'); rig.restart(hard=False); import_all(rig); at = where('a start')
    if how == 'open' and out(): x = out()[0]; f.N[x] = 'x'; resume(x); f.N.update({i: 'x' for i in lists(rig)['history'] if i not in f.N}); at = where('the outside one opened'); rig.restart(hard=False); import_all(rig); at = where('a start')
    print('RESULT %s %s: T\'s words are at last in %s' % (how, b, at or 'no session')); panics(rig)
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
