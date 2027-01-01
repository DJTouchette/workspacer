"""claude|codex|copilot|pi|acp: words while they stream (with pauses longer than the index waits), at once after a revert, and a chat that had no words when the engine last started."""
from search_life_lib import *
import re
p = sys.argv[1]; rig = Rig('edge-' + p); ids = []
def q(w, id): return any(h['session_id'] == id and h['kind'] == 'assistant' for h in find(rig, w)[0])
def bad(m): BAD.append(m); print('FAIL', m, flush=True)
try:
    rig.start(); a = rig.launch(p, 'hello there\nSAY hi'); ids.append(a); rig.has(a, 'hi'); rig.settled(a)
    empty = rig.launch(p) if p in ('claude', 'codex') else None
    W = ['stream' + c * 3 for c in 'abcde']; rig.say(a, 'go\nSLOW 60\nSAY ' + ' '.join(W)); seen = {}; t0 = time.time()
    while time.time() - t0 < 64 and len(seen) < 5:
        text = [str(t) for k, t in rig.chat(a) if k == 'assistant_text']
        for w in W:
            there = any(w in t for t in text)
            if w not in seen and there:
                if not q(w, a): bad('%s streamed, in the chat, not found' % w)
                else: seen[w] = round(time.time() - t0, 1)
        for w in list(seen):
            if not q(w, a): bad('%s lost %.0f s on' % (w, time.time() - t0)); del seen[w]
        time.sleep(.7)
    print('   words found at', seen, flush=True); rig.settled(a, 20); see(rig, 'streamed', ids, [(w, a) for w in W])
    if p == 'codex':
        for n in range(4):
            rig.say(a, 'undoask%s\nSAY undosaid%s' % ('abcd'[n], 'abcd'[n])); rig.has(a, 'undosaid' + 'abcd'[n]); rig.settled(a)
            if n % 2: time.sleep(12)
            u = [i for i in rig.items(a) if i['kind'] == 'user_message'][-1]
            rig.bus('sessions.revert', {'sessionId': a, 'userMessageId': u.get('uuid') or u.get('message_id')})
            hits = [[h for h in find(rig, w + 'abcd'[n])[0]] for w in ('undoask', 'undosaid')]
            if any(hits): bad('taken back, found at once: %s' % hits)
            if n == 2: rig.kill(); rig.start(); hits = find(rig, 'undosaidc')[0]; bad('taken back, found after kill') if hits else None
        see(rig, 'reverts', ids, [('streamaaa', a)], [('undosaid' + c, None) for c in 'abcd'])
    if empty:
        rig.settled(empty); time.sleep(2); rig.end(empty, 10); print('   empty one', rig.row(empty).get('transcript_path'), rig.chat(empty))
        rig.stop(); rig.start(); time.sleep(6)
        files = glob.glob(rig.home + ('/.claude/projects/**/*.jsonl' if p == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True); print('   files', len(files))
        f = [f for f in files if empty in f]
        if p == 'claude':
            c = ['claude', '--dangerously-skip-permissions', *(['--resume', empty] if f else ['--session-id', empty]), '-p', 'lateask\nSAY latesaid']
            r = subprocess.run(c, env=rig.env(), cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL); print('   outside', r.stdout[-80:], r.stderr[-200:])
            ids.append(empty); see(rig, 'empty one went on outside', ids, [('latesaid', empty)])
finally: over(rig)
