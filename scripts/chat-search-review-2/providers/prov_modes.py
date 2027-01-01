"""Searches of Claude sessions in odd modes: starting (for 8 s), waiting for a permission, compacting, and after each a kill -9. Words
said before and those of a subagent are found in each; no search is slow. prov_modes.py"""
from search_life_lib import *
rig = Rig('modes'); ids = []; must = []
def see_(name, *more):
    t = time.time(); modes = [rig.row(i).get('mode') for i in ids]; see(rig, name, ids, must + list(more), n=6); print('   %-28s modes %s' % (name, modes), flush=True)
def go(n, **m):
    i = rig.launch('claude', 'plum%s\nCHILD kid%s 0 kit%s\nSAY pear%s said' % (n, n, n, n), **m); rig.has(i, 'pear%s said' % n); rig.settled(i); ids.append(i); must.extend([(w + n, i) for w in ('plum', 'pear', 'kit')]); return i
try:
    rig.start(); a = go('aa', skipPermissions=False); b = go('bb'); c = go('cc', transport='pty'); see_('at rest')
    rig.say(a, 'plumperm\nASKPERM\nSAY pearperm said'); time.sleep(2); must.append(('plumperm', a)); see_('waits for a permission')
    rig.kill(); rig.start(); see_('killed while it waits'); print('   approve', rig.tried(lambda: rig.bus('sessions.approve', {'sessionId': a, 'decision': 'yes'}))); rig.has(a, 'pearperm said', 20) and must.append(('pearperm said', a)); see_('answered')
    rig.say(b, '/compact'); time.sleep(1); print('   mode', rig.row(b).get('mode'), rig.row(b).get('compacting')); see_('compacting'); rig.kill(); rig.start(); time.sleep(5); see_('killed while it compacts'); rig.settled(b)
    rig.say(b, 'plumafter\nSAY pearafter said'); rig.has(b, 'pearafter said', 20); must.append(('pearafter said', b)); see_('after it')
    rig.end(c); open(rig.home + '/starts', 'w').write('8'); rig.launch('claude', 'plumstart\nSAY pearstart said', resume=c, transport='pty'); see_('starts again'); rig.kill(); rig.start(); see_('killed while it starts'); os.remove(rig.home + '/starts'); rig.settled(c, 20); time.sleep(3); print('   chat', rig.chat(c)[-3:])
    rig.end(a); r0 = rig.tried(lambda: rig.launch('claude', 'plumnew\nSAY pearnew said', resume=a)); see_('starting (stream)'); rig.has(a, 'pearnew said', 20); must.append(('pearnew said', a)); see_('started')
finally: over(rig)
