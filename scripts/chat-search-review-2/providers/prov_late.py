"""S2 again: how long after its row is in the provider's file are words found, and is it said meanwhile (`incomplete`)?
prov_late.py stream|pty [runs]. Cases per run: a subagent (waited for / in the background), a chat of a running session and
of a stopped one that goes on in a terminal outside. A search every 0.1 s all the time. "silent" = answers without the
words and without `incomplete` that were ASKED after the row was in the file."""
from search_life_lib import *
import threading
tr = sys.argv[1]; runs = int(sys.argv[2]) if len(sys.argv) > 2 else 5
rig = Rig('late-' + tr); more = {'transport': tr}; late = {}
def files(word): return subprocess.run(['grep', '-rlE', '"text": ?"%s' % word, rig.home + '/.claude/projects'], capture_output=True, text=True).stdout.split()
def watch(case, word, sid, agent, limit=14):
    wrote = None; silent = told = 0; t0 = time.time()
    while time.time() - t0 < limit:
        if wrote is None and files(word): wrote = time.time()
        asked = time.time(); hits, inc = find(rig, word); hits = [h for h in hits if h['kind'] == 'assistant' and h['session_id'] == sid and bool(h.get('agent_id')) == agent]
        if hits:
            late.setdefault(case, []).append((round(time.time() - wrote, 2) if wrote else 0, silent, told)); strict(rig, case, word); return
        if wrote and asked > wrote: silent += not inc; told += bool(inc)
        time.sleep(.1)
    late.setdefault(case, []).append(('never in %d s' % limit, silent, told))
try:
    rig.start(); s = rig.launch('claude', 'hello\nSAY hi', **more); rig.has(s, 'hi'); rig.settled(s)
    for r in range(runs):
        L = 'abcdefghij'[r]
        rig.say(s, 'look\nCHILD kid%s 1.3 narwhal%sx|narwhal%sy\nSAY parentdone%s' % (L, L, L, L))
        watch('subagent, first words', 'narwhal%sx' % L, s, True); watch('subagent, later words', 'narwhal%sy' % L, s, True)
        rig.has(s, 'parentdone' + L); rig.settled(s)
        rig.say(s, 'look\nCHILDBG bg%s 2.5 walrus%s\nSAY parentfree%s' % (L, L, L)); rig.has(s, 'parentfree' + L); rig.settled(s)
        watch('background subagent, parent at rest', 'walrus%s' % L, s, True)
        t = threading.Thread(target=rig.outside, args=(s, 'beside\nSAY beluga%s' % L)); t.start(); watch('running, goes on in a 2nd terminal', 'beluga%s' % L, s, False, 8); t.join()
    rig.end(s); time.sleep(1); find(rig, 'hi')
    for r in range(runs):
        L = 'abcdefghij'[r]
        t = threading.Thread(target=rig.outside, args=(s, 'outside\nCHILD out%s 0.5 dugong%s\nSAY manatee%s' % (L, L, L))); t.start()
        watch('stopped, goes on outside: subagent', 'dugong%s' % L, s, True); watch('stopped, goes on outside', 'manatee%s' % L, s, False); t.join(); time.sleep(r * 1.1)
    for c, l in late.items(): print('%-38s (s after the row, silent answers, told) %s' % (c, l))
finally: over(rig)
