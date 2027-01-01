"""prov_clearkid.py stream|pty [runs]: what a subagent said in a conversation that was left with /clear before anybody searched: done
before the /clear (kit), and one in the background that says more after it (tail). Found while the session runs, after it ends, after a
restart, and with chats.db removed?"""
from search_life_lib import *
tr = sys.argv[1]; rig = Rig('clearkid-' + tr); ids = []; tell = {}
def look(phase):
    for k, i in enumerate(ids):
        for w in ('kit', 'tail', 'newk', 'parent'):
            t = time.time(); first = None
            while time.time() - t < 7:
                h, inc = find(rig, w + 'xyz'[k]); ok = any(x['session_id'] == i and x['kind'] == 'assistant' for x in h); first = first or (ok, bool(inc))
                if ok: break
                time.sleep(.4)
            tell.setdefault(phase, []).append('%s%s %s%s' % (w, 'xyz'[k], 'found' if first[0] else 'late' if ok else 'NOT FOUND', '' if ok or inc else ' (silent)'))
    print('%-26s %s' % (phase, ', '.join(tell[phase])), flush=True)
    st, r = rig.http('GET', '/sessions/%s/subagents/onex/conversation' % ids[0]); print('      its subagent opened: %s %s' % (st, str(r.get('items') or r)[:160]), '; listed:', [s['id'] for s in rig.row(ids[0]).get('subagents') or []], '; chats.db:', sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True).execute("select group_concat(agent_id) from chats where agent_id != ''").fetchone(), flush=True)
try:
    rig.start()
    find(rig, 'warm'); time.sleep(3)   # the import of all after the start is over
    for k in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3):
        L = 'xyz'[k]; i = rig.launch('claude', 'hello\nSAY hi', transport=tr); ids.append(i); rig.has(i, 'hi'); rig.settled(i)
        rig.say(i, 'go\nCHILD one%s 0 kit%s\nCHILDBG two%s 5 early%s|tail%s\nSAY parent%s' % ((L,) * 6)); rig.has(i, 'parent' + L); rig.settled(i)
        rig.say(i, '/clear'); time.sleep(1.5); rig.say(i, 'next\nCHILD new%s 0 newk%s\nSAY after%s' % (L, L, L)); rig.has(i, 'after' + L); rig.settled(i)
    time.sleep(11); look('running, after /clear'); rig.http('POST', '/chats/import'); time.sleep(4); look('running, import of all')
    rig.kill(); rig.start(); look('killed'); [rig.end(i) for i in ids]; time.sleep(5.2); look('stopped'); time.sleep(5); look('stopped, later'); rig.http('POST', '/chats/import'); time.sleep(4); look('stopped, import of all')
    rig.kill(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); o.until_indexed(rig, 30); look('no chats.db')
finally: over(rig)
