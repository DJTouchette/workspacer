#!/usr/bin/env python3
"""The chat's own words, which no rollout has (approvals, notes, errors, model switches, a message that was lost, a cut
answer, a steered message, one of another agent; also `react`, `sub`), and then something that makes the engine settle the
whole chat against the whole rollout: is anything of it gone, moved or there twice?
   whole.py <stream|pty> <way> [parts=all]
ways: back (a turn said and taken back), killback, fork, forkat (at the last message), hack (the place is taken out of chats.db at rest),
out (stopped; a turn outside), outback (a turn outside, taken back there), outback1 (the last turn of the chat is taken back outside), outcompact"""
from hist_lib import *
import sqlite3
t, way = sys.argv[1:3]; parts = (sys.argv[3:] or ['allow,deny,model,error,steer,cut,died,lost,agent,async'])[0].split(','); r = HistRig('whole-%s-%s' % (way, '-'.join(parts)[:40]), t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
P = lambda path, body: r.http('POST', '/sessions/%s/%s' % (id, path), body)
chat = lambda i=None: plain(whole(r, i or id))
def esc(n): return 'CALL exec_command ' + json.dumps({'cmd': 'echo m-esc%d > %s/o%d' % (n, r.root, n), 'sandbox_permissions': 'require_escalated', 'justification': 'need it'}) + '\n'
def kids(i=None): return [plain(r.bus('sessions.subagentConversation', {'sessionId': i or id, 'agentId': k['id']}).get('items') or []) for k in r.row(i or id).get('subagents') or []]
def reactions(i=None):
    c = r.http('GET', '/sessions/%s/conversation?reactions=x' % (i or id))[1]; n = {x.get('message_id') or x.get('uuid'): (x.get('text') or '')[:8] for x in c['items']}; return sorted((x['emoji'], n.get(x['message_id'], '??')) for x in (c.get('reactions') or {}).get('items', []))
def card(): return r.until(lambda: r.row(id).get('mode') == 'approval' or r.row(id).get('pending'), 20)
def over(e): r.has(id, e, 40) or print('   (no %s: %s)' % (e, show(chat()[-4:]))); r.settled(id, 20); time.sleep(.4)
def part(p):
    if p == 'allow': r.say(id, 'Q20 b\n%sSAY end-20' % esc(1)); card(); P('approve', {'decision': 'yes'}); over('end-20')
    if p == 'deny': r.say(id, 'Q21 b\n%sTOOL echo m-21\nSAY end-21' % esc(2)); card(); P('approve', {'decision': 'no', 'reason': 'not now'}); over('end-21')
    if p == 'model': P('model', {'model': 'gpt-5.1-codex-mini'}); r.turn(id, 'Q22 b\nTOOL echo m-22\nSAY end-22', 'end-22'); P('model', {'model': 'gpt-5.4'})
    if p == 'error': r.say(id, 'Q23 b\nTOOL echo m-23\nFAIL 400'); time.sleep(3); r.settled(id)
    if p == 'steer': r.say(id, 'Q24 b\nTOOL echo m-24; sleep 2\nSAY end-x'); time.sleep(1.2); r.say(id, 'Q25 steered\nTOOL echo m-25\nSAY end-25'); over('end-25')
    if p == 'cut': r.say(id, 'Q26 b\nTOOL echo m-26\nSLOW 9\nSAY a26 b c d e f g h i j k l end-26'); r.has(id, 'a26 b c', 20); r.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); time.sleep(1); r.settled(id)
    if p == 'died': r.say(id, 'Q27 b\nTOOL echo m-27\nSLOW 9\nSAY a27 b c d e f g h i j k l end-27'); r.has(id, 'a27 b c', 20); r.end(id); time.sleep(1); r.launch('codex', None, resume=id, transport=t, skipPermissions=False); r.settled(id); time.sleep(1)
    if p == 'lost': # sent into a turn, and Codex dies before it takes it
        r.say(id, 'Q28 b\nTOOL echo m-28; sleep 6\nSAY end-28'); time.sleep(1); r.say(id, 'Q29 lost\nSAY end-29'); time.sleep(.4); r.end(id); time.sleep(1); r.launch('codex', None, resume=id, transport=t, skipPermissions=False); r.settled(id); time.sleep(1)
    if p == 'agent': print('   agent', r.mcp_call('send_message', {'sessionId': id, 'text': 'Q30 from another\nTOOL echo m-30\nSAY end-30'})[1][:80]); over('end-30')
    if p == 'ask': print('   ask', str(P('ask-fork', {'question': 'Q31 what\nSAY end-31'}))[:200]); time.sleep(1)
    if p == 'react': r.turn(id, 'Q33 b\nSAY r33 end-33', 'end-33'); [print('   react', P('react', {'by': 'user', 'messageId': r.mid(id, w), 'emoji': e})[0]) for w, e in (('r33', '👍'), ('end-1', '🎉'), ('Q33', '😄'))]
    if p == 'sub': r.turn(id, 'Q34 b\nCALL own@spawn_agent %s\nWAIT 3\nTOOL echo m-34\nSAY end-34' % json.dumps({'message': 'Q35 k\nTOOL echo m-351\n%sSAY kid end-35' % (FO % 35)}), 'end-34'); time.sleep(2)
    if p == 'async': r.turn(id, 'Q32 b\n%sTOOL echo m-32\nSAY end-32' % (FO % 32), 'end-32')
try:
    r.start(); id = r.first(skipPermissions=False)
    for p in parts: part(p); print('  ', p, show(chat()[-5:], 44), flush=True)
    r.turn(id, 'Q50 c\nTOOL echo m-50\nSAY end-50', 'end-50'); x = lambda l: [i for i in l if 'm-fo-' not in i[1] or i[0] == 'user_message']
    # A steered message goes to where the file has it: what it passes is not looked at.
    x = (lambda y: lambda l: [i for i in y(l) if i not in (('tool_result', ' ERROR'), ('tool_result', 'm-24'))])(x); a = x(chat()); print('before', show(a, 44)); ra, ka = reactions(), kids(); print('reactions', ra, 'kids', [show(k, 20) for k in ka]); other = None; cut = lambda l: l[:next(n for n, i in enumerate(l) if i[1].startswith('Q50 '))]
    if 'back' in way and not way.startswith('out'):
        r.turn(id, 'Q60 gone\nTOOL echo m-60\nSAY end-60', 'end-60'); print('back', r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, 'Q60')})['ok'])
        if way == 'killback': r.restart(); r.settled(id)
        time.sleep(2)
    if way == 'fork': other = r.bus('launch.fork', {'sessionId': id})['sessionId']
    if way == 'forkat': r.turn(id, 'Q60 x\nSAY end-60', 'end-60'); a2 = x(chat()); other = r.bus('launch.fork', {'sessionId': id, 'atMessageId': r.mid(id, 'Q60')})['sessionId']; check('source untouched', lost(a2, x(chat())))
    if other: time.sleep(2); check('fork: copied', differ(x(chat(other)), a)); id = other
    th = thread_of(r, id)
    if way.startswith('out') or way == 'hack': r.end(id); time.sleep(1); check('stopped', lost(a, x(chat()))); r.stop()
    if way == 'hack':
        d = sqlite3.connect(r.root + '/data/chats.db'); rows_ = d.execute('select rowid, cursor from chats').fetchall()
        for n, c in rows_:
            c = json.loads(c); c.pop('files', None); d.execute('update chats set cursor = ? where rowid = ?', (json.dumps(c), n))
        d.commit(); d.close(); r.start()
    if way.startswith('out'):
        o = Outside(r, th)
        if way != 'outback1' and way != 'outcompact': o.turn('Q60 z\nTOOL echo m-60\nSAY end-60')
        if way == 'outcompact': o.compact()
        if way.startswith('outback'): o.back('Q50 ' if way == 'outback1' else 'Q60 '); o.turn('Q61 z\nTOOL echo m-61\nSAY end-61')
        o.close(); r.start(); a = cut(a) if way == 'outback1' else a
    time.sleep(1); check('%s %s: nothing is lost' % (t, way), lost(a, x(chat()))); print('after ', show(x(chat()), 44))
    if way == 'outback1': check('what was taken back is gone', '' if 'end-50' not in str(chat()) else '      it is there')
    if r.row(id).get('mode', 'stopped') == 'stopped': r.launch('codex', None, resume=id, transport=t); r.settled(id); time.sleep(1); check('resumed', lost(a, x(chat())))
    r.say(id, 'Q70 d\nTOOL echo m-70\nWAIT 3\n%sSAY end-70' % (FO % 70)); time.sleep(1.2); r.restart(); over('end-70'); check('a turn with a kill', lost(a, x(chat()))); print('last  ', show(x(chat()), 44))
    r.restart(); time.sleep(1); check('killed again', lost(a, x(chat()))); way == 'outback1' or check('reactions', '' if 'fork' in way or reactions() == ra else '      %s, were %s' % (reactions(), ra)); print('reactions', reactions()); k = kids(); check('kids', '' if not ka or 'fork' in way or [[i for i in y if 'm-fo-' not in i[1]] for y in k] == [[i for i in y if 'm-fo-' not in i[1]] for y in ka] else '      %s' % [show(y, 20) for y in k]); r.end(id); time.sleep(1); was = chat(); r.anew(); own = lambda l: [i for i in l if not re.match('Denied|Q25 ', i[1])]; check('all of an import is there, in its order', lost([i for i in own(chat()) if 'm-fo-' not in i[1]], own(was))); f = [i for i in was if 'm-fo-' in i[1] and i[0] == 'tool_use']
    check('calls only the file has are in their place', lost([i for i in own(chat()) if 'm-fo-' not in i[1] or i in f or i[0] == 'user_message'], own(was))); done(r)
finally: r.close()
