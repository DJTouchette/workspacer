#!/usr/bin/env python3
"""Claude ends in a call and is resumed; the call's result gets behind the call once the session stops, and what was said
after it gets new numbers. What hangs on that: reactions, a reader's place (`sinceSeq` of get_conversation, `since` of
the engine), the last reply, a fork at a message, the same after kills.   moved.py stream|pty [turns]"""
from clib_here import *
t = sys.argv[1]; more = int((sys.argv[2:] or ['3'])[0]); rig = CRig('moved-%s-%s' % (t, BUILD))
def dead(id):
    for p in filter(str.isdigit, os.listdir('/proc')):
        try:
            if id.encode() in open('/proc/%s/cmdline' % p, 'rb').read() and ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % p, 'rb').read(): os.kill(int(p), 9)
        except OSError: pass
def conv(since=None): return rig.http('GET', '/sessions/%s/conversation%s' % (id, '' if since is None else '?since=%d' % since))[1]
def line(i): x = i.get('text') or i.get('content') or (i.get('input') or {}).get('command') or ''; return i['kind'].split('_')[-1][:4] + ':' + ' '.join(str(x).split())[:14]
def see(c=None): return [line(i) for i in (c or conv())['items'] if i['kind'] in ('user_message', 'assistant_text', 'tool_use', 'tool_result')]
def reacts():
    c = conv(); at = {i.get('message_id') or i.get('uuid'): line(i) for i in c['items']}; return sorted((x['emoji'], at.get(x['message_id'], '??')) for x in (c.get('reactions') or {}).get('items', []))
def last(): return json.loads(rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1])
def place(at): return json.loads(rig.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': at})[1])
def mid(w): return next(i.get('message_id') or i.get('uuid') for i in conv()['items'] if (i.get('text') or '').startswith(w))
def go(w): rig.say(id, 'Q%s\nSAY %s' % (w, w)); rig.has(id, w, 30); rig.settled(id)
try:
    rig.start(); id = rig.launch('claude', 'Qone\nSAY one', transport=t); rig.has(id, 'one'); rig.settled(id); rig.say(id, 'Qcut\nTOOL sleep 30; echo x\nSAY never'); until(lambda: any(i['kind'] == 'tool_use' for i in conv()['items']), 20); time.sleep(.7); rig.kill(); dead(id); rig.start(); time.sleep(1.5)
    rig.launch('claude', 'Qtwo\nSAY two', resume=id, transport=t); rig.has(id, 'two', 40); rig.settled(id); [go('n%d' % n) for n in range(more)]
    for w, e in (('one', '👍'), ('Qcut', '🎉'), ('two', '❤️'), ('Qtwo', '😀')): print('react', w, rig.http('POST', '/sessions/%s/react' % id, {'by': 'user', 'messageId': mid(w), 'emoji': e})[0])
    time.sleep(.8); was = reacts(); before = conv(); seq, epoch = before['seq'], before.get('epoch'); print('running', see(), 'seq', seq, was, 'result there', any(x.startswith('resu') for x in see()))
    want = [x for x in see() if not x.startswith('resu')]
    def check(when):
        now = see(); r = [n for n, x in enumerate(now) if x.startswith('resu')]; u = [n for n, x in enumerate(now) if x.startswith('use:')]
        say_([x for x in now if not x.startswith('resu')] == want, when + ': the words in order', now); say_(len(r) == 1 and r[0] == u[0] + 1, when + ': one result, behind its call', now); say_(reacts() == was, when + ': reactions', reacts()); say_(want[-1].split(':')[1] in json.dumps(last()), when + ': the last reply', last())
    rig.end(id); time.sleep(1); check('stopped'); c = conv(seq); print('since %d of then: ' % seq, see(c) if c.get('items') else c.get('items'), {k: c.get(k) for k in ('seq', 'reset', 'first_seq', 'epoch')}, 'mcp', [line(i) for i in place(seq).get('items', [])])
    ids = conv(); say_(ids['seq'] >= seq and len(ids.get('item_ids') or []) == len(ids['items']) and sorted(set(ids['item_ids'])) == ids['item_ids'], 'the numbers go up', ids.get('item_ids'))
    rig.restart(); check('killed, up'); rig.launch('claude', 'Qlast\nSAY last', resume=id, transport=t); rig.has(id, 'last', 40); rig.settled(id); time.sleep(.5); want += ['mess:Qlast SAY last', 'text:last']; check('resumed')
    at = conv()['seq']; rig.say(id, 'Qz\nSAY zed'); rig.has(id, 'zed'); rig.settled(id); time.sleep(.5); got = [line(i) for i in conv(at)['items']]; say_([x for x in got if x[:4] in ('mess', 'text')] == ['mess:Qz SAY zed', 'text:zed'], 'a reader that goes on from now gets just the new', got); want += ['mess:Qz SAY zed', 'text:zed']
    f = rig.bus('launch.fork', {'sessionId': id, 'atMessageId': mid('Qn0') if more else mid('Qlast')})['sessionId']; rig.settled(f); time.sleep(1.2); me, id = id, f; print('a fork before Qn0', see()); id = me
    rig.end(id); time.sleep(1); check('stopped again'); rig.stop(); rig.drop_chats(); rig.start(); time.sleep(.5); was = reacts() if not reacts() else was; now = see(); say_([x for x in now if not x.startswith('resu')] == want, 'imported: the words', now)
finally: done(rig)
