#!/usr/bin/env python3
"""Delete from History through the hub: which files of Workspacer's had the chat's words before, which still have them after
(1.5 s, 6 s, after a stop, after the next start).  COV_ROOTS=... PYTHONPATH=kit python3 hubdel.py [claude codex ...]
The chat has a first message, a name, queued messages, a tool, a search for its words, hand-off briefs and a message another agent sent."""
import sys, os, sqlite3
from rig import *
def own(rig, words):
    out = {}
    for d, dirs, fs in os.walk(rig.root):
        rel = os.path.relpath(d, rig.root)
        if rel.startswith(('home/.claude', 'home/.codex', 'home/.local/share/opencode', 'home/.pi', 'home/.copilot', 'project/.git')): continue
        for f in fs:
            if f == 'model.jsonl' or f.startswith('.claude.json'): continue
            try: b = open(d + '/' + f, 'rb').read()
            except OSError: continue
            n = {w: b.count(w.encode()) for w in words if w.encode() in b}
            if n: out[rel + '/' + f] = n
    return out
def t(f):
    try: return f()
    except Exception as e: return 'REFUSED ' + str(e)[:160]
for p in sys.argv[1:] or ['claude', 'codex', 'copilot', 'antigravity', 'acp', 'pi', 'opencode']:
    rig = Rig('hubdel-' + p)
    W = ['firstpapaya', 'namedguava', 'queuedlychee', 'saidquince', 'goaldurian', 'toolsalak']
    try:
        rig.start(); id = rig.launch(p, 'firstpapaya please\nTOOL echo toolsalak\nSAY saidquince done'); keep = rig.launch(p, 'SAY other chat')
        rig.has(id, 'saidquince', 40); rig.settled(id)
        did = dict(rename=t(lambda: rig.bus('sessions.rename', {'sessionId': id, 'name': 'namedguava', 'title': 'namedguava'})), search=t(lambda: len(json.dumps(rig.bus('sessions.search', {'query': 'firstpapaya'})))),
                   slow=t(lambda: rig.say(id, 'SLOW 3\nSAY saidquince again')), queue=t(lambda: rig.bus('sessions.queueAdd', {'sessionId': id, 'text': 'queuedlychee later'})),
                   brief=t(lambda: str(rig.bus('launch.handoffBrief', {'sessionId': id}))[:60]))
        time.sleep(4); rig.settled(id); before = own(rig, W); rig.end(id); time.sleep(1)
        r = t(lambda: rig.bus('sessions.forget', {'sessionId': id})); out = {}
        at = time.time(); out['at once'] = own(rig, W)
        time.sleep(1.5); out['1.5 s'] = own(rig, W); time.sleep(5); out['6 s'] = own(rig, W)
        rig.stop(); out['stopped'] = own(rig, W); rig.start(); time.sleep(4); out['next start'] = own(rig, W)
        rows = {m: id in json.dumps(t(lambda: rig.bus(m, {}))) for m in ('sessions.history', 'sessions.recent', 'sessions.snapshots')}
        print(json.dumps({'agent': p, 'did': did, 'before': before, 'forget': r, **out, 'id_listed': rows, 'id_in': sorted(own(rig, [id]))}, ensure_ascii=False, indent=1), flush=True)
    except Exception as e: print(p, 'RIG', repr(e)[:400], flush=True)
    finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
