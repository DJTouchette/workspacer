#!/usr/bin/env python3
"""Deleted from History: who still shows the chat's text? sessions.forDirectory, sessions.outside, the MCP tools, search.
  COV_BIN=... fordir3.py CASE ...   CASE: agent, agent:clear, agent:resume, agent:terminal, agent:kill (hub killed between), agent:old (launched and deleted on main, then COV_BIN)"""
import sys
import rig as rigmod
from rig import *
def shown(rig, id, word, ids=()):
    out = {}
    calls = {'forDirectory': ('sessions.forDirectory', {'cwd': rig.project}), 'outside': ('sessions.outside', {}), 'history': ('sessions.history', {}), 'recent': ('sessions.recent', {}), 'search': ('sessions.search', {'query': word}), 'snapshots': ('sessions.snapshots', {})}
    for n, (m, q) in calls.items():
        try: t = json.dumps(rig.bus(m, q)).replace('"query": "%s"' % word, '')
        except Exception as x: t = 'REFUSED ' + str(x)[:80]
        if word in t or any(i in t for i in (id, *ids)) or t.startswith('REF'): out[n] = [r[:230] for r in t.split('{') if word in r or id in r][:3] or t[:90]
    for tool, a in (('list_resumable_sessions', {'cwd': rig.project}), ('search_conversations', {'query': word}), ('get_conversation', {'session_id': id, 'sessionId': id}), ('get_transcript', {'sessionId': id})):
        try: bad, t = rig.mcp_call(tool, a)
        except Exception as x: bad, t = True, 'EXC ' + str(x)[:80]
        if word in t.replace('"query": "%s"' % word, '').replace('"query":"%s"' % word, ''): out['mcp ' + tool] = t[max(0, t.find(word) - 100):][:200]
    return out
def t(f):
    try: return f()
    except Exception as x: return 'REFUSED ' + str(x)[:150]
for case in sys.argv[1:] if __name__ == '__main__' else []:
    p, _, how = case.partition(':'); rig = Rig('fd-%s-%s-%d' % (p, how or 'plain', os.getpid())); new = rigmod.BIN
    try:
        if how == 'old': rigmod.BIN = S + '/bin/main/dev'
        rig.start(); more = {'transport': 'pty', 'mode': 'terminal'} if how == 'terminal' else {}
        id = rig.launch(p, 'firstpapaya secret\nSAY saidquince done', **more); keep = rig.launch(p, 'keptmango\nSAY other'); time.sleep(9)
        if how == 'clear': print('  clear', t(lambda: rig.say(id, '/clear'))); time.sleep(3); print('  say', t(lambda: rig.say(id, 'firstpapaya afterclear\nSAY more'))); time.sleep(5)
        if how == 'resume': rig.end(id); time.sleep(1); print('  resume', t(lambda: rig.launch(p, 'firstpapaya again\nSAY more', resume=id))); time.sleep(6)
        before = shown(rig, id, 'firstpapaya'); rig.end(id); time.sleep(1); d = t(lambda: rig.bus('sessions.forget', {'sessionId': id})); time.sleep(1); a = shown(rig, id, 'firstpapaya')
        if how in ('kill', 'old'): rig.kill(); rigmod.BIN = new; rig.start(); time.sleep(4)
        else: rig.stop(); rig.start(); time.sleep(4)
        b = shown(rig, id, 'firstpapaya'); other = 'keptmango' in json.dumps(t(lambda: rig.bus('sessions.forDirectory', {'cwd': rig.project})))
        print(json.dumps({'case': case, 'before': sorted(before), 'deleted': d if isinstance(d, str) else d.get('ok'), 'after': a or 'nowhere', 'after a new start': b or 'nowhere', 'the other chat is listed': other}, ensure_ascii=False), flush=True)
    except Exception as x: print(case, 'RIG', repr(x)[:300], flush=True)
    finally: rigmod.BIN = new; rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
