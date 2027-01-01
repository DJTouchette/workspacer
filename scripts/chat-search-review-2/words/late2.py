"""How long words in a Claude file are missing without a word while somebody searches every 0.25 s: of a running chat's
subagent, of a stopped chat continued in a terminal, and of a running chat continued in a second terminal. late2.py [runs]"""
import sys
from rig import *
RUNS = int(sys.argv[1]) if len(sys.argv) > 1 else 3
rig = Rig('late2')
def path(s): return '%s/.claude/projects/%s/%s' % (rig.home, rig.project.replace('/', '-').replace('.', '-'), s)
def write(f, s, text, parent=None, **more):
    os.makedirs(os.path.dirname(f), exist_ok=True); last = None
    if os.path.exists(f):
        for l in open(f):
            try: last = json.loads(l).get('uuid') or last
            except ValueError: pass
    with open(f, 'a') as h: h.write(json.dumps({'type': 'assistant', 'uuid': str(uuid.uuid4()), 'parentUuid': last, 'sessionId': s, 'cwd': rig.project, 'timestamp': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime()), 'message': {'id': 'msg_' + uuid.uuid4().hex[:12], 'type': 'message', 'role': 'assistant', 'model': 'claude-opus-4-8', 'content': [{'type': 'text', 'text': text}], 'stop_reason': 'end_turn', 'usage': {'input_tokens': 1, 'output_tokens': 1}}, **more}) + '\n')
def look(q):
    r = rig.bus('sessions.search', {'query': q}); return [(h['kind'], h['provider'], h.get('agent_id')) for h in r['results']], r.get('incomplete')
def measure(what, q):
    t = time.time(); silent = 0
    while time.time() - t < 20:
        hits, inc = look(q)
        if hits: print('%-34s found after %.1f s, silent misses before %d %s' % (what, time.time() - t, silent, hits), flush=True); return
        silent += not inc; time.sleep(.25)
    print('%-34s NOT found in 20 s, silent %d, incomplete %s' % (what, silent, inc), flush=True)
try:
    rig.start(); run = rig.launch('claude', 'SAY hello'); rig.has(run, 'hello'); rig.settled(run); st = rig.launch('claude', 'SAY hello'); rig.has(st, 'hello'); rig.settled(st); rig.end(st); time.sleep(1); look('warm')
    print(os.listdir(os.path.dirname(path(run))))
    for n in range(RUNS):
        for warm in (0, 2): 
            write(path(run) + '/subagents/agent-a%d%d.jsonl' % (n, warm), run, 'narwhal%d%d by subagent' % (n, warm), isSidechain=True, agentId='a%d%d' % (n, warm)); measure('subagent of a running chat', 'narwhal%d%d' % (n, warm))
        write(path(st) + '.jsonl', st, 'quoll%d said outside' % n); measure('stopped chat, other terminal', 'quoll%d' % n)
        write(path(run) + '.jsonl', run, 'otter%d said outside' % n); measure('running chat, second terminal', 'otter%d' % n)
    print('in the running chat', [t for t in rig.chat(run) if 'otter' in str(t)]); rig.end(run); time.sleep(6); print('after it stopped', look('otter0'), [t for t in rig.chat(run) if 'otter' in str(t)])
finally: rig.close()
