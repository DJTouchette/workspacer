#!/usr/bin/env python3
"""A terminal moved to another account and back: does it take a message?
Prints the screen.   moveback.py one|default [clear]   ('one': a profile that names ~/.claude)"""
from clib import *
back = sys.argv[1]; rig = CRig('clara-moveback-%s-%s' % (back, BUILD)); other = rig.home + '/.claude-two'
os.makedirs(other); shutil.copy(rig.home + '/.claude/settings.json', other); shutil.copy(rig.home + '/.claude.json', other + '/.claude.json')
screen = lambda s: re.sub(r'\s+', ' ', re.sub(r'\x1b\[[0-9;?]*[a-zA-Z]|\x1b[\]P][^\x07]*\x07|\x1b.', ' ', rig.http('GET', '/sessions/%s/output' % s.id)[1]['text']))[-500:]
move = lambda s, p: (rig.bus('sessions.endAndResume', {'sessionId': s.id, 'profileId': p}), rig.settled(s.id, 30), time.sleep(1.5), print('moved, config_root', repr(rig.row(s.id).get('config_root')), 'mode', rig.row(s.id).get('mode'), '\n   ', screen(s)))
try:
    rig.start(); rig.bus('profiles.add', {'name': 'two', 'configDir': other}); rig.bus('profiles.add', {'name': 'one', 'configDir': rig.home + '/.claude'}); pid = {p['name']: p['id'] for p in rig.bus('profiles.list', {})}
    s = S(rig, 'aa', 'pty').begin(); s.turn()
    if 'clear' in sys.argv: s.clear(); s.turn()
    move(s, pid['two']); s.turn(); move(s, pid['one'] if back == 'one' else 'default'); s.turn(); s.right('back')
finally: done(rig)
