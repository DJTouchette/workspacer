#!/usr/bin/env python3
"""T says t1, /clear, t2 under c27, with O open beside it: T is in doubt. Its first
transcript is then deleted (as Claude cleans up), before the update or after it.
T is open through the update. Are its own words kept, and which hooks still name that file?
  H_NEXT=f1|p13|c27 gone_since.py <before|after>-<act>
act: closed | clear | other (/resume into O's conversation) | back (/resume into its own first) | say; H_QUITS=1: O ended 2.5 s before T's /clear
Then T is ended, resumed as a terminal, resumed in the app, forked; a start after each."""
from rule import *
when, act = sys.argv[1].split('-'); b = NEXT; f = F('gs-%s-%s-%s' % (when, act, b), 'c27'); rig = f.rig; bad = []; seen = {}
def drop(): [os.remove(p) for p in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % t.id)]; print('  deleted T.jsonl')
def where(at):
    L = lists(rig)['history']; W = {i: chat_words(rig, i) for i in L}; every = {w for x in W.values() for w in x}
    lost = [w for w in t.chat + o.chat if w not in every]; twice = [i for i, x in W.items() if len(x) != len(set(x))]; foreign = [w for w in W.get(t.id, []) if w not in t.chat]
    print('  %-22s' % at, {f.N.get(i, i[:6]): x for i, x in W.items() if i != o.id or [w for w in x if w not in o.chat]}, '| nowhere', lost, '| another\'s in T', foreign, '| outside', [f.N.get(c.get('id', ''), c.get('id', '')[:6]) for c in rig.bus('sessions.outside', {})['conversations']], '| T', rig.row(t.id).get('mode'), flush=True)
    seen[at] = {'T': W.get(t.id, []), 'lost': lost, 'foreign': foreign}
    if twice: bad.append((at, 'twice', twice))
    return lost
def start(): rig.restart(hard=False); import_all(rig); time.sleep(1)
def resume(how):
    w, p = t.prompt()
    try: rig.launch('claude', p, resume=t.id, transport=how)
    except Exception as e: print('  refused', how, str(e)[:160])
    time.sleep(9); ok = any(r['answer'].get('text') == 'said-' + w for r in rig.requests()); t.chat += ['ask-' + w, 'said-' + w] if ok else []; print('  resume', how, 'answered' if ok else 'no answer', rig.row(t.id).get('mode')); f.kill(t) if rig.row(t.id).get('mode') != 'stopped' else 0
try:
    use('c27'); rig.start(); o = f.new('O'); t = f.new('T')
    if os.environ.get('H_QUITS'): keys(rig, o.id, '/exit'); time.sleep(2.5)      # so near T's /clear that nothing tells whose x is
    f.cmd(t, '/clear'); name_all(rig, f.N)
    if when == 'before': drop()
    last_ = sql(rig, 'select max(id) m from events')[0]['m']; rig.kill(); use(b); rig.start(); import_all(rig); time.sleep(3)
    if when == 'after': drop()
    where('updated')
    if act == 'clear': f.cmd(t, '/clear')
    if act == 'other': keys(rig, t.id, '/resume ' + o.id); time.sleep(5)
    if act == 'back': keys(rig, t.id, '/resume ' + t.id); time.sleep(5); f.say(t)
    if act == 'say': f.say(t)
    time.sleep(2); name_all(rig, f.N); where(act)
    if act == 'closed': f.end(t)
    else: f.kill(t)
    time.sleep(1); start(); where('ended, a start')
    for how in ('pty', 'stream'): resume(how); where('resumed ' + how); start(); where('a start')
    try: i = rig.bus('launch.fork', {'sessionId': t.id})['sessionId']; f.N[i] = 'fork'; time.sleep(6); print('  fork', rig.row(i).get('mode'))
    except Exception as e: print('  fork refused', str(e)[:160])
    where('forked'); start(); where('at last'); show(rig, f.N, 'at last')
    print('  hooks since the update that name T.jsonl:', [(f.N.get(e['session_id'], e['session_id'][:6]), e['event_type'], json.loads(e['payload_json']).get('source') or json.loads(e['payload_json']).get('reason')) for e in sql(rig, 'select * from events where id > ? order by id', last_) if str(json.loads(e['payload_json']).get('transcript_path')).endswith(t.id + '.jsonl')])
    print('  all hooks since:', [(f.N.get(e['session_id'], e['session_id'][:6]), e['event_type'], f.N.get(os.path.basename(str(json.loads(e['payload_json']).get('transcript_path')))[:-6])) for e in sql(rig, 'select * from events where id > ? order by id', last_)])
    json.dump(seen, open('/home/user/rev/logs/hidden/gs/%s%s.json' % ('q-' if os.environ.get('H_QUITS') else '', sys.argv[1]) + '.' + b, 'w')); panics(rig)
    say_(not bad and not seen['at last']['lost'], '%s %s: no word is in no listed session, none twice' % (sys.argv[1], b), [bad, seen['at last']['lost']])
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
