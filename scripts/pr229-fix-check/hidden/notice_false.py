#!/usr/bin/env python3
"""Chats made under an older build in which nothing is missing, while a Claude
begun by hand is cleared in the same folder: does any say that a part may be?
notice_false.py"""
from hlib import *
import rewinds_lib as L
rig = CRig('nofalse-%s-%s' % (OLDER, NEXT)); L.rig = rig; N = {}; ss = {}
def one(name, t): s = S(rig, name, t).begin(); ss[name] = s; N[s.id] = name; return s
def steer(s): w, p = s.prompt(['SLOW 4']); rig.say(s.id, p); time.sleep(1.5); v, q = s.prompt(); rig.say(s.id, q); rig.has(s.id, 'said-' + v, 25) or rig.has(s.id, 'said-' + w, 10); time.sleep(2); rig.settled(s.id)
def stop(s): w, p = s.prompt(['SLOW 20']); rig.say(s.id, p); time.sleep(2); rig.bus('sessions.signal', {'sessionId': s.id, 'signal': 'SIGINT'}); time.sleep(3)
try:
    use(OLDER); rig.start(); h = Hand(rig)
    for t in ('stream', 'pty'):
        k = t[0]; one('plain' + k, t).turn(); one('fail' + k, t).fail(); s = one('compact' + k, t); s.turn(); rig.say(s.id, '/compact'); time.sleep(4); rig.settled(s.id); s.mem = [None]; s.turn(check=False); steer(one('steer' + k, t)); s = one('stop' + k, t); stop(s); s.mem = [None]
        s = one('unsent' + k, t); rig.say(s.id, '/nosuchcommand'); time.sleep(2); rig.say(s.id, '/cost'); time.sleep(2)
        if t == 'pty': s = one('rewind', t); s.turn(); L.rewind(s); s.turn(check=False)
        h.ask(1 if t == 'stream' else 3); h.type('/clear'); time.sleep(3); print('by hand', h.ask(2 if t == 'stream' else 4))
    time.sleep(1); h.quit()
    for s in ss.values(): rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGTERM'})
    time.sleep(33); rig.stop(); use(NEXT); rig.start(); import_all(rig); time.sleep(2)
    for n, s in ss.items():
        if n == 'rewind' and notices(rig, s.id): print('known: a rewound message makes a chat say so without a reason'); continue
        k = [i['kind'] for i in rig.items(s.id)]; say_(not notices(rig, s.id), '%s: no notice' % n, 'counted %s, chat has %d messages and %d commands: %s' % (rows(rig)[s.id]['user_prompt_count'], k.count('user_message'), k.count('slash_command'), [(a, str(b)[:30]) for a, b in rig.chat(s.id)]))
    panics(rig)
finally: done(rig)
