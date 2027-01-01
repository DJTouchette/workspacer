"""prov_clear.py stream|pty: Claude over three /clear: words from before each are found, each once: running, killed, restarted,
stopped, resumed, with chats.db removed (from `earlier_transcripts`), when the last conversation has nothing yet, with the row's
earlier files deleted or grown outside, and deleted from History (nothing comes back)."""
from search_life_lib import *
tr = sys.argv[1]; rig = Rig('clear-' + tr); more = {'transport': tr}; a = None; has = []; L = iter('abcdefghijklmnop')
def say(slow=''): rig.row(a).get('mode') != 'stopped' or rig.resume('claude', a); w = 'lynx%s' % next(L) * 1; rig.say(a, 'otter%s\nCHILD kid%s 0 kit%s\n%sSAY %s said' % (w, w, w, slow, w)); rig.has(a, w + ' said', 30) or print('  no answer', w); rig.settled(a); has.append(w); time.sleep(.6)
def phase(name, ids=None, kids=True): see(rig, name, [a], [(x + w, a) for w in has for x in ('', 'otter') + (('kit',) if kids else ())], n=12)
def row():
    c = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True); r = c.execute('select transcript_path, earlier_transcripts from sessions where id=?', (a,)).fetchone(); c.close(); return os.path.basename(r[0] or ''), [os.path.basename(x) for x in json.loads(r[1] or '[]')]
def drop():
    rig.kill(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); rig.http('POST', '/chats/import')
try:
    rig.start(); a = rig.launch('claude', 'first\nSAY begun', **more); rig.has(a, 'begun'); rig.settled(a); say(); say()
    for n in range(3): rig.say(a, '/clear'); time.sleep(2.5); rig.settled(a); phase('cleared %d' % n); say(); phase('went on %d' % n)
    print('   row', row()); rig.kill(); rig.start(); phase('killed'); print('   row', row()); say(); phase('went on')
    rig.stop(); rig.start(); phase('restarted'); drop(); phase('no chats.db, running'); say(); phase('and went on')
    rig.say(a, '/clear'); time.sleep(2); rig.kill(); rig.start(); phase('cleared and killed'); say(); print('   row', row()); rig.say(a, '/clear'); time.sleep(2)
    rig.end(a); phase('stopped after /clear'); print('   row', row()); drop(); o.until_indexed(rig, 30); phase('no chats.db, stopped')
    rig.resume('claude', a); say(); phase('resumed'); print('   row', row()); rig.end(a); time.sleep(1)
    early = row()[1]; fs = {os.path.basename(f): f for f in glob.glob(rig.home + '/.claude/projects/*/*.jsonl')}
    rig.outside(early[0][:-6], 'otterold\nSAY lynxold said'); time.sleep(5.5); hits = find(rig, 'lynxold')[0]; print('   an earlier file went on outside: found', len(hits)); rig.http('POST', '/chats/import'); time.sleep(5); print('   after an import', len(find(rig, 'lynxold')[0]))
    strict(rig, 'earlier grown', 'lynxold'); phase('earlier grown'); os.remove(fs[early[1]]); phase('an earlier file is gone'); rig.stop(); rig.start(); phase('and restarted')
    if os.environ.get('GONE'): drop(); o.until_indexed(rig, 30); missing = [w for w in has if not find(rig, w)[0]]; print('   without chats.db and that file, missing', missing, find(rig, missing[0] if missing else 'zz')[1])
    print('   delete', rig.http('POST', '/sessions/%s/forget' % a)); gone = [x + w for w in has for x in ('', 'otter', 'kit')] + ['lynxold']
    for name, do in (('deleted', lambda: 0), ('import', lambda: (rig.http('POST', '/chats/import'), time.sleep(4))), ('restarted', lambda: (rig.stop(), rig.start(), rig.http('POST', '/chats/import'), time.sleep(3)))): do(); see(rig, name, [], [], [(w, None) for w in gone], n=0)
finally: over(rig)
