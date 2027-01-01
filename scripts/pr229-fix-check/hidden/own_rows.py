#!/usr/bin/env python3
"""Rows the newer build wrote itself, taken for an older one's?
own_rows.py <how> [alive]
cut | cutsecond | cutother | cutresume: a /clear (the second one; one within
seconds of another terminal's; a /resume into another session) in a terminal and
kill -9 as soon as the row names the new transcript, before its list does;
back | backtwice: new, older, new, each time with a turn, a /clear and a turn;
plain: new, new. `dead` (with cut...): the agents die too, and the list is as it
was before, which a kill at the right moment leaves (`cut` alone shows it). `alive`: the terminal stays open all the time."""
from hlib import *
how = sys.argv[1]; dead = 'dead' in sys.argv; alive = 'alive' in sys.argv; rig = CRig('own-%s-%s-%s' % ('-'.join(sys.argv[1:]), OLDER, NEXT)); N = {}
def row(s): r = sql(rig, 'select transcript_path p, earlier_transcripts e from sessions where id=?', s.id)[0]; return r['p'], r['e']
def look(when): name_all(rig, N); show(rig, N, when); got = chat_words(rig, t.id); print('    LOOK', when, '| lost', [w for w in t.chat if w not in got], '| foreign', [w for w in got if w not in t.chat], '| twice', sorted({w for w in got if got.count(w) > 1}), '| order', 'ok' if [w for w in t.chat if w in got] == [w for w in got if w in t.chat] else got, flush=True); return got
def switch(b):
    if not alive and rig.row(t.id).get('mode') != 'stopped': rig.http('POST', '/sessions/%s/signal' % t.id, {'signal': 'SIGKILL'}); time.sleep(2)
    rig.kill() if alive else rig.stop(); use(b); rig.start(); time.sleep(3); import_all(rig); time.sleep(1)
    if not alive: rig.launch('claude', None, resume=t.id, transport='pty'); time.sleep(6)
try:
    use(NEXT); rig.start(); o = S(rig, 'oo', 'pty').begin(); N[o.id] = 'OTHER'; t = S(rig, 'tt', 'pty').begin(); N[t.id] = 'T'; time.sleep(2)
    if how.startswith('cut'):
        if how == 'cutsecond': keys(rig, t.id, '/clear'); time.sleep(4); typed(t); time.sleep(2)
        if how == 'cutother': keys(rig, o.id, '/clear'); time.sleep(3)
        if how == 'cutresume': o.end(); time.sleep(1)
        was, was_list = row(t); rig.http('POST', '/sessions/%s/input' % t.id, {'text': '/resume ' + o.id if how == 'cutresume' else '/clear', 'newline': False}); time.sleep(.5); rig.http('POST', '/sessions/%s/input' % t.id, {'text': '\r', 'newline': False})
        end = time.time() + 15
        while time.time() < end and row(t)[0] == was: time.sleep(.0005)
        rig.kill(); p, e = row(t); inlist = os.path.basename(p) in (e or ''); print('killed; the row names', p[-12:], 'its list has it:', inlist, e and len(json.loads(e))); time.sleep(4)
        if dead:
            for pid in filter(str.isdigit, os.listdir('/proc')):
                try:
                    if ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and int(pid) != rig.fake.pid: os.kill(int(pid), 9)
                except OSError: pass
            sql(rig, 'update sessions set earlier_transcripts=? where id=?', was_list, t.id, write=True)
        rig.start(); time.sleep(3); p2, e2 = row(t); print('after the start the row names', p2[-12:], 'the same' if p2 == p else 'ANOTHER', e2 and len(json.loads(e2))); dead or typed(t); time.sleep(3); look('a turn on'); rig.restart(); time.sleep(3); look('again'); dead or t.end(); time.sleep(33); rig.restart(); import_all(rig); look('stopped')
    else:
        for b in ([OLDER, NEXT] * (2 if how == 'backtwice' else 1) if how != 'plain' else [NEXT, NEXT]):
            typed(t); time.sleep(2); keys(rig, t.id, '/clear'); time.sleep(4); typed(t); time.sleep(3); look('a /clear'); switch(b); look('now ' + b)
        typed(t); time.sleep(3); look('a turn on')
    t.end() if rig.row(t.id).get('mode') != 'stopped' else None; time.sleep(1); rig.restart(hard=False); import_all(rig); look('up again'); w, x = t.prompt(); rig.launch('claude', x, resume=t.id, transport='pty'); print(rig.has(t.id, 'said-' + w, 40)); t.chat += ['ask-' + w, 'said-' + w]; time.sleep(2)
    print('its Claude knew', [v for a, b in [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w][-1]['turns'] for v in words(a, b)]); look('resumed'); panics(rig)
finally: done(rig)
