#!/usr/bin/env python3
"""The end of a terminal behind a change of its transcript: the row names the file it last wrote to, the chat is
whole, a resume goes on in that conversation, and a start without chats.db gives the same chat.
  H_NEXT=f2 ends.py <from>-<act>-<end>
from: new (this build alone) | open (t1 under c27, open through the update) | old (t1 /clear t2 ended under c27,
      resumed by this build) | doubt (the same with another terminal there)
act: none | clear | clearnow (/clear and /exit at once) | other (/resume into O's) | branch | app (ended, resumed in the app)
end: exit | kill (kill -9 of the engine right behind the last SessionEnd) | mid (right behind the SessionEnd of the
     change itself) | down (the terminal is closed while the engine is down)
nopath-launch-x: the engine is killed before the first hook, and hears the end first | nopath-said-x: the same, and it answered a prompt meanwhile | nopath-sql-x: the row's path and hooks are taken out"""
from rule import *
import signal as sg
src, act, end = sys.argv[1].split('-'); b = NEXT; name = sys.argv[1]; bad = []
def check(ok, what, why=''): ok or bad.append(what); print('  %-4s %s %s' % ('ok' if ok else 'BAD', what, '' if ok else '| ' + str(why)[:600]), flush=True)
def nend(): return sql(rig, "select count(*) n from events where session_id=? and event_type='SessionEnd'", t.id)[0]['n']
def wait_end(n, secs=15):
    e = time.time() + secs
    while nend() <= n and time.time() < e: time.sleep(.002)
    return nend() > n
def up(hard=False): rig.restart(hard=hard); import_all(rig); time.sleep(1.5)
def path(): return os.path.basename(str(rows(rig)[t.id]['transcript_path']))[:-6]
def truth():
    """The conversation with T's newest word, and all it says."""
    fs = rig.files(); own = [w for w in t.chat if any(w in x for x in fs.values())]
    hit = [i for i, x in fs.items() if own and own[-1] in x]; return (hit[-1], fs[hit[-1]]) if hit else (None, [])
def look(when, nofile=False):
    got = chat_words(rig, t.id); mine = [w for w in got if w in t.chat]; other = [w for w in got if w not in t.chat]; i, x = truth(); r = rows(rig)[t.id]
    short = lambda p: f.N.get(os.path.basename(str(p))[:-6], os.path.basename(str(p))[:6])
    print('  %s: chat %s | row in %s earlier %s | newest word in %s | mode %s' % (when, got, short(r['transcript_path']), [short(p) for p in json.loads(r.get('earlier_transcripts') or '[]')], f.N.get(i, str(i)[:6]), rig.row(t.id).get('mode')))
    check(mine == t.chat, when + ': whole, once, in order', 'lacks %s' % [w for w in t.chat if w not in mine]); check(not [w for w in other if w not in also], when + ': nobody else\'s', other)
    if not nofile: check(path() == i, when + ': the row names the file last written to', '%s, not %s' % (short(r['transcript_path']), f.N.get(i, str(i)[:6])))
    return got
def resume(how='pty'):
    i, x = truth(); w, p = t.prompt(); rig.launch('claude', p, resume=t.id, transport=how); q = until(lambda: [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w], 25); time.sleep(2.5)
    if not q and act == 'launch': print('  its Claude finds no conversation: it never wrote one'); t.n -= 1; return
    if not q: check(False, 'the resume answers', rig.row(t.id).get('mode')); return
    t.chat += ['ask-' + w, 'said-' + w]; return [v for c, d in q[-1]['turns'] for v in words(c, d) if v != 'ask-' + w], x
also = []; f = None
try:
    if src in ('old', 'doubt'):
        flow_ = {'old': 'clear1', 'doubt': 'clear-other-idle'}[src]; f = restore(flow_, 'c27', STORE + '/%s-c27.tgz' % flow_); rig = f.rig; t = [x for x in f.ss if x.label == 'T'][0]; use(b); rig.start(); import_all(rig); time.sleep(1); look('updated')
        if act == 'other' and src == 'old': o = f.new('O'); keys(rig, o.id, '/exit'); time.sleep(3)
        elif act == 'other': o = [x for x in f.ss if x.label == 'O'][0]
        knew = resume(); print('  resumed, its Claude knew', knew)
    else:
        f = F('ends-%s-%s' % (name, b), 'c27'); rig = f.rig; use('c27' if src == 'open' else b); rig.start()
        if act == 'other': o = f.new('O'); keys(rig, o.id, '/exit'); time.sleep(3)
        if src == 'nopath' and act in ('launch', 'said'):
            t = S(rig, 'tt', 'pty'); w, p = t.prompt() if act == 'said' else (0, None); t.id = rig.launch('claude', p, transport='pty'); rig.kill(); t.chat = ['ask-' + w, 'said-' + w] if w else []; print('  hooks heard before the kill', len(sql(rig, 'select id from events'))); time.sleep(6); f.add(t, 'T')
        else: t = f.new('T')
        if src == 'open': rig.kill(); use(b); rig.start(); import_all(rig); time.sleep(3)
    if act == 'other': also = o.chat[:]
    if src == 'nopath':
        if act == 'sql': rig.kill(); sql(rig, 'update sessions set transcript_path=NULL where id=?', t.id, write=True); sql(rig, 'delete from events where session_id=?', t.id, write=True)
        rig.start(); time.sleep(3); n = 0; print('  before the end: row', [(r['transcript_path'], r['user_prompt_count']) for r in rows(rig).values()], 'events', len(sql(rig, 'select id from events')))
    n = nend()
    if act in ('clear', 'other', 'branch'):
        keys(rig, t.id, {'clear': '/clear', 'branch': '/branch'}.get(act) or '/resume ' + o.id)
        if end == 'mid': print('  the change was heard:', wait_end(n)); rig.kill(); time.sleep(.5); rig.start(); import_all(rig)
        time.sleep(4); f.say(t)
    if act == 'app':
        keys(rig, t.id, '/exit'); print('  ended:', wait_end(n)); time.sleep(3); print('  in the app, its Claude knew', resume('stream'))
    n = nend(); i0, x0 = truth()
    if end == 'down':
        rig.kill(); want = ('HOME=' + rig.home).encode(); hit = []
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and os.path.basename(open('/proc/%s/cmdline' % pid, 'rb').read().split(b'\0')[0].decode()).startswith('claude'): os.kill(int(pid), sg.SIGHUP); hit.append(pid)
            except (OSError, PermissionError): pass
        print('  closed with the engine down:', len(hit)); time.sleep(4); rig.start(); import_all(rig); time.sleep(3)
    else:
        if act == 'clearnow': keys(rig, t.id, '/clear')
        if act == 'app': rig.end(t.id)
        else: keys(rig, t.id, '/exit')
        k = 2 if act == 'clearnow' else 1; heard = wait_end(n + k - 1)
        if end == 'kill': rig.kill(); time.sleep(1); rig.start(); import_all(rig)
        print('  the end was heard:', heard); time.sleep(3)
    name_all(rig, f.N); print('  hooks', [e for e in events(rig, f.N) if e[0] != 'O'][-7:])
    cleared = act in ('clearnow', 'launch'); A = look('ended', cleared); up(); B = look('a start', cleared)
    if src != 'nopath' or act != 'launch':
        rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); C = look('without chats.db', cleared); check(C == B, 'without chats.db: the same chat', [B, C])
    r = resume('stream' if act == 'app' else 'pty')      # one that is in the app by now takes no message with a resume as a terminal, c27 neither
    if r and cleared: print('  after the cleared one its Claude knew', r[0]); check(True, 'resumed')
    elif r: check(r[0] == r[1], 'the resume goes on in the conversation last written to', 'knew %s, should %s' % r)
    look('resumed', cleared and not r); n = nend(); rig.end(t.id) if act == 'app' else (keys(rig, t.id, '/exit'), wait_end(n)); time.sleep(2); up(True); D = look('resumed, ended, a start', cleared and not r)
    rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); E_ = look('at last, without chats.db', cleared and not r); check(E_ == D, 'at last without chats.db: the same chat', [D, E_])
    check(panics(rig), 'no panic'); say_(not bad, '%s %s' % (name, b), bad)
finally: f and (f.rig.close(), shutil.rmtree(f.rig.root, ignore_errors=True))
