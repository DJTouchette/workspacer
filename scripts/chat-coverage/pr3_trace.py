#!/usr/bin/env python3
"""Which reads of a chat open a provider's own file: every read is asked for
under strace, in each state, and the files opened meanwhile are listed.
   pr3_trace.py [claude|codex ...]      (needs strace)"""
import sys
from agents_lib import *
providers = sys.argv[1:] or ['claude', 'codex']
rig = AgentsRig('pr3-trace'); OWN = ('/.claude/projects', '/.codex/sessions', '/.codex/archived', '/transcripts/', '/tmp/claude-')
where = rig.root + '/strace.txt'


def trace():
    p = subprocess.Popen(['strace', '-f', '-qq', '-s', '400', '-e', 'trace=openat,open', '-o', where, '-p', str(rig.serve.pid)], stderr=subprocess.DEVNULL); time.sleep(1.5); return p


def during(run, wait=.5):
    at = os.path.getsize(where) if os.path.exists(where) else 0
    try: said = run()
    except Exception as e: said = repr(e)[:150]
    time.sleep(wait); f = open(where, errors='replace'); f.seek(at); found = {}
    for l in f:
        m = re.search(r'open(?:at)?\((?:[A-Z_]+, )?"([^"]+)", ([A-Z_|]+).*= (-?\d+)', l)
        if m and any(o in m[1] for o in OWN) and 'O_WRONLY' not in m[2]:
            name = re.sub(r'[0-9a-f]{8}-[0-9a-f-]{27}', '<id>', m[1].split('/home/', 1)[-1]); name += '' if int(m[3]) >= 0 else ' (none)' ; found[name] = found.get(name, 0) + 1
    return said, found


def phase(name, ids, kids):
    t = trace()
    _, idle = during(lambda: None, 4); print('== %s: with nobody asking, 4 s: %s' % (name, json.dumps(idle)), flush=True)
    for p, id in ids.items():
        b = lambda m, **a: lambda: rig.bus(m, dict({'sessionId': id}, **a)); g = lambda path: lambda: rig.http('GET', '/sessions/%s%s' % (id, path)); m = lambda tool, **a: lambda: rig.mcp_call(tool, dict({'sessionId': id}, **a))
        todo = {'conversation': g('/conversation'), 'page': g('/conversation?limit=2&before=3'), 'summary': g('/conversation?summary_source=1'), 'find': g('/find?q=kiwi'), 'search': lambda: rig.http('GET', '/search?q=kiwi'), 'transcript': g('/transcript'), 'session': g(''), 'sessions': lambda: rig.http('GET', '/sessions'), 'history': lambda: rig.http('GET', '/history'), 'checkpoints': g('/checkpoints'), 'handoff': lambda: rig.http('POST', '/sessions/%s/handoff' % id, {'no_persist': True}),
                'sessions.conversation': b('sessions.conversation'), 'sessions.transcript': b('sessions.transcript'), 'sessions.snapshot': b('sessions.snapshot'), 'sessions.find': b('sessions.find', query='kiwi'), 'sessions.search': lambda: rig.bus('sessions.search', {'query': 'kiwi'}), 'sessions.history': lambda: rig.bus('sessions.history', {}), 'sessions.recent': lambda: rig.bus('sessions.recent', {}), 'sessions.stats': b('sessions.stats'), 'sessions.analytics': b('sessions.analytics'), 'sessions.get': b('sessions.get'), 'sessions.checkpoints': b('sessions.checkpoints'), 'sessions.forDirectory': lambda: rig.bus('sessions.forDirectory', {'cwd': rig.project}), 'sessions.outside': lambda: rig.bus('sessions.outside', {}), 'launch.handoffBrief': b('launch.handoffBrief'),
                'lookout.catchUp': b('lookout.catchUp'), 'mcp get_conversation': m('get_conversation'), 'mcp get_transcript': m('get_transcript'), 'mcp get_snapshot': m('get_snapshot'), 'mcp list_agents': lambda: rig.mcp_call('list_agents', {'includeEnded': True}), 'mcp list_resumable_sessions': lambda: rig.mcp_call('list_resumable_sessions', {'cwd': rig.project}), 'cli logs': lambda: rig.cli('logs', id).stdout}
        if kids.get(p): todo['subagentConversation'] = b('sessions.subagentConversation', agentId=kids[p]); todo['subagent, again'] = todo['subagentConversation']
        for what, run in todo.items():
            said, found = during(run); new = {k: v for k, v in found.items() if k not in idle}
            if new or isinstance(said, str) and 'Refused' in said: print('   %-9s %-7s %-28s %s %s' % (name, p, what, json.dumps(new), said[:160] if isinstance(said, str) and 'Refused' in said else ''), flush=True)
    t.terminate(); t.wait()


try:
    rig.start(); ids, kids = {}, {}; args = {'claude': ('Agent', {'description': 'look', 'prompt': 'SAY child-kiwi', 'subagent_type': 'general-purpose', 'run_in_background': False}), 'codex': ('spawn_agent', {'message': 'SAY child-kiwi'})}
    for p in providers:
        ids[p] = rig.launch(p, 'OWN\nTOOL echo x\nCALL %s %s\nSAY parent-kiwi' % (args[p][0], json.dumps(args[p][1]))); rig.has(ids[p], 'parent-kiwi'); rig.settled(ids[p]); time.sleep(2)
        subs = rig.row(ids[p]).get('subagents') or []; kids[p] = subs[0]['id'] if subs else None
    print(ids, kids); phase('running', ids, kids)
    rig.restart(); time.sleep(3); phase('killed+up', ids, kids)
    for i in ids.values(): rig.end(i)
    time.sleep(1); phase('stopped', ids, kids); rig.restart(); time.sleep(14); phase('stopped+up', ids, kids)
finally: rig.close()
