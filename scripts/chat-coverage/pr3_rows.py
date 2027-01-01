#!/usr/bin/env python3
"""What a session's row, list entry, plan, background tasks and History entry lose
when the provider's files are gone: compared with a restart that kept them.
pr3_rows.py claude|codex"""
from juno_common import *

provider = sys.argv[1]
rig = JunoRig('pr3-rows-' + provider, config=config(summaryProvider='claude'))
check = Checks('rows-' + provider)
OWN = {'claude': ['.claude/projects'], 'codex': ['.codex/sessions', '.codex/archived_sessions']}
PLAN = {'claude': 'CALL ToolSearch {"query": "select:TaskCreate,TodoWrite"}\nCALL TaskCreate {"subject": "step-olive", "description": "d"}'}.get(provider, '')
# Changes with every look or start.
LOOSE = re.compile(r'at$|At$|_ms$|Ms$|epoch|pid|port|seq|updated|uptime|last_|age|now', re.I)
# Usage is read from the provider's files by design; these say where files and the engine are.
FILES = ('lastActivity', 'usage', 'promptCache', 'prompt_cache', 'executionEngine', 'execution_engine', 'transcript')


def flat(v, at=''):
    if isinstance(v, dict): return {k2: x for k, y in v.items() for k2, x in flat(y, at + '.' + k).items()}
    if isinstance(v, list): return {at: json.dumps(v)[:200]}
    return {at: v}


def facts(id):
    get = lambda m, p: rig.bus(m, p)
    rows = {'snapshot': get('sessions.snapshot', {'sessionId': id}), 'list': next((r for r in get('sessions.snapshots', {}) if r['sessionId'] == id), 'NOT LISTED'),
            'history': next((r for r in get('sessions.history', {})['sessions'] if r['sessionId'] == id), 'NOT LISTED'), 'recent': id in json.dumps(get('sessions.recent', {})), 'directory': id in json.dumps(get('sessions.forDirectory', {'cwd': rig.project})),
            'resumable': id in rig.mcp_call('list_resumable_sessions', {'cwd': rig.project})[1], 'agents': id in rig.mcp_call('list_agents', {'includeEnded': True})[1]}
    return {k: v for k, v in flat(rows).items() if not LOOSE.search(k.split('.')[-1]) and not any(f in k for f in FILES)}


def same(phase, id, was):
    now = facts(id); diff = {k.replace('.list.', '.l.'): (was.get(k), now.get(k)) for k in sorted({*was, *now}) if was.get(k) != now.get(k)}
    # The bare restart is there to compare with: what it drops was never kept.
    (check.note if 'restarted' in phase else check)(phase, 'rows and lists are as they were', str(diff)[:6000] if 'restarted' in phase else lambda: (not diff, str(diff)[:6000]))
    return now


def main():
    rig.start(); ids = []
    for _ in range(2):
        id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); rig.say(id, ask(2, PLAN)); rig.has(id, 'answer-2-kiwi'); rig.settled(id); ids.append(id)
    live, off = ids; rig.end(off); time.sleep(3)
    if provider == 'claude': check('running', 'the plan is on the row', lambda: ('step-olive' in json.dumps(rig.bus('sessions.snapshot', {'sessionId': live}).get('plan')), rig.chat(live)[-8:]))
    was = {id: facts(id) for id in ids}
    rig.kill(); rig.start(); rig.settled(live); time.sleep(3)
    for name, id in (('running', live), ('stopped', off)): was[id] = same(name + ', restarted', id, was[id])
    rig.kill(); [shutil.rmtree(rig.home + '/' + o, ignore_errors=True) for o in OWN[provider]]; rig.start(); rig.settled(live); time.sleep(3)
    for name, id in (('running', live), ('stopped', off)): same(name + ', files gone', id, was[id])
    rig.end(live); time.sleep(2); rig.kill(); rig.start(); time.sleep(3); stopped = facts(live); rig.kill(); shutil.rmtree(rig.root + '/data/transcripts', ignore_errors=True); rig.start(); time.sleep(3)
    same('ended, copies gone', live, stopped); same('stopped, copies gone', off, was[off])


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
