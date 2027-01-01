#!/usr/bin/env python3
"""One answer of Claude with text behind a call, and a call behind that: call 1, text, call 2. Its file may have the
result of call 1 behind the text. Is the chat the same while it runs, after a kill of the engine, stopped, and as an
import into an empty chats.db?   text_behind.py stream|pty [kill]"""
from clib_here import *
t = sys.argv[1]; kill = 'kill' in sys.argv; rig = CRig('behind-%s-%s' % (t, BUILD)); H = os.path.dirname(os.path.abspath(__file__))
rig.fake = subprocess.Popen(['python3', H + '/mix_model.py', str(rig.model), rig.log])
def see(id):
    out = []
    for i in rig.items(id):
        x = i.get('text') or i.get('content') or (i.get('input') or {}).get('command') or ''; x = x if isinstance(x, str) else json.dumps(x)
        out.append({'user_message': 'U', 'assistant_text': 'A', 'tool_use': 'C', 'tool_result': 'R'}.get(i['kind'], i['kind'][:6]) + ':' + ' '.join(x.split())[:22])
    return out
try:
    rig.start(); id = rig.launch('claude', 'one\nSAY said-one', transport=t); rig.has(id, 'said-one'); rig.settled(id); n = 0
    for gap in ([['text', 'between-a']], [['text', 'between-b']] * 1):
        n += 1; mix = [['tool', 'Bash', {'command': os.environ.get('FIRST', 'sleep 4; echo first') + str(n), 'description': 'x'}], *gap, ['tool', 'Bash', {'command': 'sleep 1; echo second%d' % n, 'description': 'x'}]]
        rig.say(id, 'go%d\nSLOW 2\nMIX %s\nSAY done%d' % (n, json.dumps(mix), n))
        if kill: time.sleep(3); rig.restart()
        rig.has(id, 'done%d' % n, 30); rig.settled(id)
    time.sleep(1); live = see(id); print('live   ', live); rig.restart(); time.sleep(1.5); again = see(id); rig.end(id); time.sleep(1); rig.restart(hard=False); stopped = see(id)
    for f in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % id): print('file   ', [(p['type'][5:], str(p.get('text') or p.get('input', {}).get('command') or p.get('content'))[:20]) for l in open(f) for m in [json.loads(l)] if m['type'] in ('user', 'assistant') for c in [m['message']['content']] if isinstance(c, list) for p in c if p['type'] != 'text' or 'between' in p['text']])
    rig.stop(); rig.drop_chats(); rig.start(); time.sleep(.5); fresh = see(id); print('import ', fresh)
    say_(again == live, 'the same after a kill at rest', again); say_(stopped == live, 'the same once stopped', stopped); say_(fresh == live, 'an import into an empty chats.db is the same', fresh)
finally: done(rig)
