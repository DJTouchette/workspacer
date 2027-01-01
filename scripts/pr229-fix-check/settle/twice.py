#!/usr/bin/env python3
"""Rollouts that are there twice. A chat with a command that was asked for, an interrupted answer and a turn that was taken
back, in two files; then the files are
   copies | goes_away | older | only_archived | zst | live_back | fork
`older`: the ones in sessions/ are an older state, those in archived_sessions/ whole. `live_back`: the copies come while the
session runs, goes back and is killed. `fork`: of the source's files, and the fork goes back.
Is nothing lost and nothing there twice?   twice.py <how> [stream|pty]"""
from settle_lib import *
import shutil
from collections import Counter
how = sys.argv[1]; t = (sys.argv[2:] or ['stream'])[0]; r = CodyRig('twice-%s-%s' % (how, t))
def until(f, wait):
    end = time.time() + wait
    while time.time() < end:
        x = f()
        if x: return x
        time.sleep(.2)
def mid(id, q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def turn(id, q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def back(id, q): r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(id, q)}); time.sleep(1.2)
def stop_in(id, q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSLOW 8\nSAY piece%d ' % (q, q, q) + ' '.join('v%d' % i for i in range(40))); r.has(id, 'v7 ', 40); r.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); time.sleep(2.5)
def all_of(id):
    steady(r, id); out = []
    for k, x in of_chat(r, id): out.append((k, re.sub(r'^.*?(?=Q\d+ )', '', x, flags=re.S)[:30] if k == 'U' else re.sub(r'"(seq|id|timestamp|uuid|message_id)": *("[^"]*"|\d+),? *', '', x)[:60]))
    return out
def same(what, had, now, more=()):
    a, b = Counter(had), Counter(now); lost = list((a - b).elements()); extra = [x for x in (b - a).elements() if not any(m in x[1] for m in more)]; order = [x for x in now if x in a] != [x for x in had if x in b] if not lost and not extra else False
    check('%s %s: %s' % (how, t, what), '' if not lost and not extra and not order else '      lost %s, more %s%s' % (lost, extra, ', other order\n      %s\n      %s' % (had, now) if order else ''))
def copy(files):
    for x in files: to = x.replace('/sessions/', '/archived_sessions/'); os.makedirs(os.path.dirname(to), exist_ok=True); shutil.copy(x, to)
def resume(id, q):
    try: r.launch('codex', 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q), resume=id, transport=t); ok = r.has(id, 'end-%d' % q, 30); r.settled(id); time.sleep(.6); return ok
    except Exception as e: print('resume refused', str(e)[:200]); return False
esc = 'CALL exec_command ' + json.dumps({'cmd': 'echo m-esc > %s/o' % r.root, 'sandbox_permissions': 'require_escalated', 'justification': 'need it'}) + '\n'
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t, skipPermissions=False); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    r.say(id, 'Q2 x\n%sSAY end-2' % esc); asked = until(lambda: r.row(id).get('mode') == 'approval' or r.row(id).get('pending'), 20); print('asked', bool(asked), r.http('POST', '/sessions/%s/approve' % id, {'decision': 'yes'})[0]); r.has(id, 'end-2', 40); r.settled(id); time.sleep(.6)
    stop_in(id, 3); turn(id, 4)
    if how == 'live_back': copy(rollouts(r))
    turn(id, 5)
    if t == 'stream': back(id, 5)
    turn(id, 6)
    if how == 'older': old = {f: os.path.getsize(f) for f in rollouts(r)}
    if how == 'older': turn(id, 7)
    if how == 'live_back':
        copy(rollouts(r)); had = all_of(id); r.restart(); time.sleep(1); same('the engine killed, joined again', had, all_of(id)); stop_in(id, 7); had = all_of(id); turn(id, 8)
        if t == 'stream': back(id, 8)
        same('went on, and back', had, all_of(id), () if t == 'stream' else ('Q8', 'm-8', 'end-8')); had = all_of(id); r.restart(); time.sleep(1); same('killed once more', had, all_of(id))
    if how == 'fork':
        b = r.bus('launch.fork', {'sessionId': id})['sessionId']; r.settled(b, 30); time.sleep(1.5); had = all_of(b); copy(rollouts(r)); turn(b, 11); stop_in(b, 12); turn(b, 13); news = ('Q11', 'm-11', 'end-11', 'Q12', 'm-12', 'piece12', 'Q13', 'm-13', 'end-13')
        now = all_of(b); same('the fork goes on', had, now, news); had = now
        if t == 'stream': back(b, 13); had = [x for x in had if '13' not in x[1]]
        copy(rollouts(r)); r.restart(); time.sleep(1); same('the fork, back, killed', had, all_of(b)); had_b = all_of(b); r.end(b)
    r.end(id); time.sleep(1); r.restart(); had = all_of(id); print(len(rollouts(r)), 'files', had); r.stop(); f = rollouts(r)
    if how in ('copies', 'goes_away', 'older'): copy(f)
    if how == 'older':
        for x in f: d = open(x, 'rb').read()[:old[x]]; open(x, 'wb').write(d)
    if how == 'only_archived':
        for x in f: to = x.replace('/sessions/', '/archived_sessions/'); os.makedirs(os.path.dirname(to), exist_ok=True); os.rename(x, to)
    if how == 'zst':
        for x in f: subprocess.run(['node', '-e', 'const fs = require("fs"); fs.writeFileSync(process.argv[2], require("zlib").zstdCompressSync(fs.readFileSync(process.argv[1])))', x, x + '.zst'], check=True)
    for n in range(2): r.start(); now = all_of(id); same('opened, %d' % n, had, now); same('fork opened, %d' % n, had_b, all_of(b)) if how == 'fork' else None; r.stop()
    if how == 'goes_away':
        shutil.rmtree(r.home + '/.codex/archived_sessions'); r.start(); same('the copies are gone', had, all_of(id)); r.stop()
    r.start(); print('resumed', resume(id, 21)); same('resumed, a turn more', had, all_of(id), ('Q21', 'm-21', 'end-21')); had = all_of(id); r.end(id); time.sleep(1); print('files', [x.split('.codex/')[1][:20] + x[-12:] for x in glob.glob(r.home + '/.codex/*sessions/**/*.jsonl*', recursive=True)]); r.restart(); same('opened again', had, all_of(id)); panics(r); print('%d bad' % len(bad))
finally: r.close()
