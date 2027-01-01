#!/usr/bin/env python3
"""Claude ends in the middle of a call and is resumed. Claude writes a result for
that call into its file as it resumes ("[Tool call interrupted: ...]"). Where
does that stand in the saved chat, and what is the last reply then?
   cut_call.py stream|pty end|agent|both     end: the session is stopped by its
user; agent: kill -9 of Claude; both: of the engine and Claude"""
import sys; sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
from rig import *
import glob
how, cut = sys.argv[1:3]; bad = []
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))


def check(ok, what, seen=''):
    print('%-4s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ' | ' + str(seen)[:900]), flush=True); bad.extend([] if ok else [what])


rig = Rig('cut-call-%s-%s' % (how, cut))
def agents():
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if int(pid) not in (rig.serve.pid, rig.fake.pid) and ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): os.kill(int(pid), 9)
        except OSError: pass
def see(): return ['%s:%s' % (k.split('_')[-1], ' '.join(str(t).split())[:34]) for k, t in rig.chat(id) if k in ('user_message', 'assistant_text', 'tool_use', 'tool_result')]
def last(): return rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1]
try:
    rig.start(); id = rig.launch('claude', 'SAY one', transport=how); rig.has(id, 'one'); rig.settled(id)
    rig.say(id, 'TOOL sleep 30; echo never\nSAY two'); end = time.time() + 30
    while not any(k == 'tool_use' for k, _ in rig.chat(id)) and time.time() < end: time.sleep(0.1)
    time.sleep(1)
    if cut == 'end': rig.end(id)
    elif cut == 'agent': agents()
    else: rig.kill(); agents(); rig.start()
    time.sleep(2); print('   cut    ', see()); rig.launch('claude', 'SAY three', resume=id, transport=how); rig.has(id, 'three', 60); rig.settled(id); time.sleep(1); print('   resumed', see()); check('three' in last(), 'the last reply, running', last()[:300])
    rig.end(id); time.sleep(1); was = see(); print('   stopped', was); check('three' in last() and 'replied' not in last(), 'the last reply, stopped', last()[:300]); c = rig.cli('logs', id, '--last'); check('three' in c.stdout, 'logs --last', c.stdout + c.stderr)
    rig.launch('claude', 'SAY four', resume=id, transport=how); rig.has(id, 'four', 60); rig.settled(id); rig.end(id); time.sleep(1); was = see(); print('   and again', was)
    rig.stop(); [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); time.sleep(0.5); fresh = see(); check(was == fresh, 'as an import into an empty chats.db', '\n     saved %s\n     fresh %s' % (was, fresh))
finally:
    rig.close(); print('== cut_call %s %s: %s' % (how, cut, bad or 'all held'))
