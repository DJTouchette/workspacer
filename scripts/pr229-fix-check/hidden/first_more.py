#!/usr/bin/env python3
"""The stored state first-other (T's first input was a /clear, so its first
transcript was never written; O was open beside it), T resumed by a newer build:
Claude finds no conversation and ends. T keeps its words, and is as usable as on c27.
  H_NEXT=f1|p13|c27 first_more.py <how>
once | twice | restart (a start between two resumes) | kill9 (the same, kill -9) | killnow (kill -9 right
behind that SessionEnd) | early (kill -9 0.3 s after the resume is asked) | fork (instead of a resume) | forkafter"""
from rule import *
how = sys.argv[1]; b = NEXT; flow_ = os.environ.get('H_FLOW', 'first-other'); f = restore(flow_, 'c27', STORE + '/%s-c27.tgz' % flow_); rig = f.rig; t = [x for x in f.ss if x.label == 'T'][0]; o = [x for x in f.ss if x.label == 'O'][0]
def where(when):
    L = lists(rig)['history']; at = {w: [f.N.get(i, i[:6]) for i in L if f.N.get(i) != 'fork' and w in chat_words(rig, i)] for x in (t, o) for w in x.chat if w.startswith('ask')}
    print('  %-26s T: %s' % (when, chat_words(rig, t.id)), '| O:', chat_words(rig, o.id), '| in:', at, '| outside:', [c.get('id', '')[:6] for c in rig.bus('sessions.outside', {})['conversations']], '| T', rig.row(t.id).get('mode'), flush=True)
    return chat_words(rig, t.id) == t.chat and chat_words(rig, o.id) == o.chat and all(len(v) == 1 for v in at.values())
def ends(): return len(sql(rig, "select id from events where session_id=? and event_type='SessionEnd'", t.id))
def resume(x, wait=9, text=True):
    w, p = x.prompt(); n = len(rig.requests())
    try: rig.launch('claude', p if text else None, resume=x.id, transport='pty')
    except Refused as e: print('  resume refused', str(e)[:160])
    if not wait: return
    time.sleep(wait); ok = any(r['answer'].get('text') == 'said-' + w for r in rig.requests()); x.chat += ['ask-' + w, 'said-' + w] if ok else []; print('  resume %s:' % x.label, 'answered' if ok else 'no answer', rig.row(x.id).get('mode'), 'its Claude knew', [words(r, q) for r, q in [z for z in rig.requests() if z['answer'].get('text') == 'said-' + w][-1]['turns'] if words(r, q)] if ok else ''); return ok
def fork(x):
    try: i = rig.bus('launch.fork', {'sessionId': x.id})['sessionId']
    except Exception as e: print('  fork refused:', str(e)[:200]); return
    time.sleep(6); f.N[i] = 'fork'; print('  fork', rig.row(i).get('mode'), chat_words(rig, i))
    n = len(rig.requests())
    try: rig.say(i, 'ask-fk-01x\nSAY said-fk-01x'); time.sleep(5)
    except Exception as e: print('  fork takes no message:', str(e)[:160])
    print('  fork then', rig.row(i).get('mode'), chat_words(rig, i), 'model heard', [words(r, q) for r, q in (rig.requests()[n:] or [{'turns': []}])[-1]['turns']]); return i
ok = []
if os.environ.get('H_GONE'): [os.remove(p) for p in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % t.id)]
if os.environ.get('H_NOIMPORT'): import_all = lambda rig: None
try:
    use(b); rig.start(); import_all(rig); time.sleep(1); ok.append(where('updated'))
    if how in ('killnow', 'early'):
        n = ends(); resume(t, 0); end = time.time() + 15
        if how == 'early': time.sleep(.3)
        else:
            while ends() == n and time.time() < end: time.sleep(.004)
        rig.kill(); print('  killed', how, 'SessionEnd heard:', ends() > n); rig.start(); import_all(rig); time.sleep(2)
    elif how == 'fork': fork(t)
    else: resume(t)
    ok.append(where(how))
    if how == 'restart': rig.restart(hard=False); import_all(rig); time.sleep(1); ok.append(where('a start'))
    if how == 'kill9': rig.restart(); import_all(rig); time.sleep(1); ok.append(where('kill -9, a start'))
    if how not in ('once', 'fork'): resume(t); ok.append(where('resumed again'))
    if how == 'twice': resume(t, text=False); ok.append(where('and again, no message'))
    if how == 'forkafter': fork(t); ok.append(where('forked after'))
    rig.restart(hard=False); import_all(rig); time.sleep(1); ok.append(where('a start'))
    if how == 'once':
        rig.stop(); rig.start(); rig.drop_chats() if 0 else None; c = rig.cli('import-chats'); print('  import-chats:', (c.stdout + c.stderr).strip()[-160:]); ok.append(where('import-chats'))
    if os.environ.get('H_DROP'): rig.stop(); rig.drop_chats(); rig.start(); time.sleep(2); ok.append(where('without chats.db')); import_all(rig); time.sleep(1); ok.append(where('and an import'))
    print('  -- usable'); show(rig, f.N, how)
    try: rig.say(t.id, 'ask-tt-77x\nSAY said-tt-77x'); time.sleep(6); print('  a message to T: taken', rig.row(t.id).get('mode'))
    except Exception as e: print('  a message to T:', str(e)[:200])
    ok.append(where('a message')); fork(t); ok.append(where('forked'))
    c = rig.cli('logs', t.id, '--last'); print('  logs --last:', (c.stdout + c.stderr).strip()[-100:])
    resume(o); ok.append(where('O resumed')); f.kill(o); print('  delete O', forget(rig, o.id)[0]); rig.restart(hard=False); import_all(rig); time.sleep(1); ok.append(chat_words(rig, t.id) == t.chat); print('  O deleted, a start: T', chat_words(rig, t.id))
    print('  delete T', forget(rig, t.id)[0]); rig.restart(hard=False); import_all(rig); time.sleep(1); L = lists(rig); print('  T is listed', t.id in L['history'], 'words of T still in', {f.N.get(i, i[:6]) for i in L['history'] if 'said-tt-01x' in chat_words(rig, i)}, 'outside', [c.get('id', '')[:6] for c in rig.bus('sessions.outside', {})['conversations']]); panics(rig)
    say_(all(ok), '%s %s: T and O keep their words, once' % (how, b), ok)
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
