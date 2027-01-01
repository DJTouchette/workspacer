"""prov_delete.py <provider[:transport]>...: a session deleted from History is not found, nor its subagents: at once, after an import
of all, after the provider's file grew or was rewritten, after kill -9 and restart; deleted while its agent is still at it (stopped a
moment ago) and while a search and an import run. Others stay."""
from search_life_lib import *
import threading
who = sys.argv[1:]; rig = Rig('del-' + '-'.join(w.replace(':', '') for w in who)); ids = {}; gone = []
name = lambda p: ''.join(c for c in p if c.isalpha())
def files(text):
    r = subprocess.run(['grep', '-rlI', text, rig.home], capture_output=True, text=True).stdout.split(); return [f for f in r if f.endswith('.jsonl')]
def refuse(rig, id):
    for _ in range(40):
        st, r = rig.http('POST', '/sessions/%s/forget' % id)
        if st != 409: return st, r
        time.sleep(.1)
    return st, r
def check(phase):
    time.sleep(.3); never = []
    for w, id in gone: never += [(w, None)]
    see(rig, phase, [i for i in ids.values()], [('stay' + name(p), i) for p, i in ids.items()], never, n=8)
    found = [w for w in ('1005-toolout',) if find(rig, w)[0]]
    if found: fail(phase + ' tool output found')
    hist = [r['session_id'] if 'session_id' in r else r.get('id') for r in rig.http('GET', '/history?limit=200')[1]['sessions']]
    for w, id in gone:
        if id in hist: fail('%s: %s back in History' % (phase, id)) ; break
        st, r = rig.http('GET', '/sessions/%s/conversation' % id)
        if st == 200 and r.get('items'): fail('%s: the deleted chat %s can be read: %d items' % (phase, w, len(r['items']))); break
def begin(p, w, slow=''):
    prov, _, tr = p.partition(':'); kid = 'CHILD kid%s 0 childgone%s\n' % (w, w) if prov == 'claude' else ''
    i = rig.launch(prov, 'ask%s\n%sTOOL echo $((1000+5))-toolout\n%sSAY %s said' % (w, kid, slow, w), **({'transport': tr} if tr else {}))
    return i
try:
    rig.start()
    for p in who:
        ids[p] = begin(p, 'stay' + name(p)); rig.has(ids[p], 'stay%s said' % name(p)); rig.settled(ids[p])
        for k in ('rest', 'busy', 'late'):
            w = k + name(p); i = begin(p, w, 'SLOW 8\n' if k != 'rest' else '')
            if k == 'rest': rig.has(i, w + ' said'); rig.settled(i)
            else: time.sleep(4 if k == 'busy' else 5)
            if k == 'busy':
                st, r = rig.http('POST', '/sessions/%s/forget' % i)
                if st != 409: fail('%s: a running session was deleted: %s %s' % (p, st, r))
            hunting = threading.Event(); r0 = Rig.__new__(Rig); r0.__dict__ = dict(rig.__dict__, ws=None)
            def hunt():
                while not hunting.is_set(): find(r0, w); rig.http('POST', '/chats/import')
            t = threading.Thread(target=hunt); t.start() if k != 'rest' else None
            rig.bus('sessions.signal', {'sessionId': i, 'signal': 'SIGTERM'}) if k != 'rest' else rig.end(i)
            st, r = refuse(rig, i)
            hunting.set(); t.join() if k != 'rest' else None
            print('   %s %s delete %s %s' % (p, k, st, str(r)[:160]), flush=True)
            if st != 200: fail('delete refused %s' % (r,))
            gone += [(x, i) for x in ((w + ' said', 'ask' + w) + (('childgone' + w,) if p.startswith('claude') else ()))]
        check(p + ': deleted')
    rig.http('POST', '/chats/import'); time.sleep(6); check('import of all'); time.sleep(4); check('agents had time to write')
    grown = 0
    for w, id in gone:
        if w.startswith('ask') or w.startswith('child'): continue
        for f in files(w):
            rows = open(f).read().splitlines(); more = [l for l in rows if w in l][-1]
            x = json.loads(more); s = json.dumps(x).replace(w, w + ' again')
            for key in ('uuid',): s = s.replace(str(x.get(key)), str(uuid.uuid4())) if x.get(key) else s
            open(f, 'a').write(s + '\n'); grown += 1
    print('   files of deleted chats that grew:', grown); find(rig, 'again'); time.sleep(6); check('their files grew'); rig.http('POST', '/chats/import'); time.sleep(4); check('and an import')
    rig.kill(); rig.start(); check('killed'); rig.http('POST', '/chats/import'); time.sleep(6); check('killed, import'); rig.stop(); rig.start(); o.until_indexed(rig, 30); check('restarted')
    for p, i in ids.items(): rig.end(i)
    check('others stopped')
    db = open(rig.root + '/data/chats.db', 'rb').read() + (open(rig.root + '/data/chats.db-wal', 'rb').read() if os.path.exists(rig.root + '/data/chats.db-wal') else b'')
    left = [w for w, _ in gone if w.encode() in db]
    if left: fail('text left in chats.db: %s' % left)
finally: over(rig)
