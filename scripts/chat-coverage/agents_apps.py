#!/usr/bin/env python3
"""What else reads a chat for somebody: a job's run output, "session finished"
events, automatic titles, boards and their card in the chat, the push "landed",
and a mention of a session.   agents_apps.py <part> ... (titles jobs boards
push mentions events; all when none is named)"""
from agents_lib import *
from agents_push import Phone

parts = sys.argv[1:] or ['titles', 'jobs', 'boards', 'push', 'mentions', 'events']
HUB = ['claude', 'codex', 'copilot', 'antigravity', 'acp']    # what the hub starts
table = Table('agents_apps')


class AppsRig(AgentsRig):
    phone = None
    def env(self): return dict(super().env(), **(self.phone.env() if self.phone else {}))


rig = AppsRig('agents-apps-' + parts[0])


def settled_with(id, text, wait=60): rig.has(id, text, wait); rig.settled(id)


def titles():
    """The title model gets the first message and the first reply."""
    for p in PROVIDERS:
        if p in ('opencode', 'pi'): continue    # a title is owed only to what the hub launched
        def go(id, word):
            row = until(lambda: next((r for r in rig.bus('sessions.snapshots', {}) if r['sessionId'] == id and r.get('autoTitle', {}).get('state') != 'pending'), None), 60)
            asked = [t for q in rig.requests() for role, t in q['turns'] if role == 'user' and 'title' in (t + q['system']).lower() and 'question-' + word in t]
            return both((bool(row), 'still pending'), (any('answer-' + word in t for t in asked), 'the title model got: %s' % asked[-1:]), ((row or {}).get('autoTitle', {}).get('state') == 'titled', 'autoTitle %s' % (row or {}).get('autoTitle')))
        w = p + '-mango'
        id = rig.launch(p, 'question-%s please\nSAY answer-%s' % (w, w), autoTitle=True)
        table.check('title made of the opening', p, 'running', lambda: go(id, w)); rig.settled(id)
        # Without a message of the launch, only the chat knows the opening.
        w2 = p + '-later'
        id2 = rig.launch(p, autoTitle=True); until(lambda: rig.row(id2).get('mode') == 'input', 30); time.sleep(1)
        rig.say(id2, 'question-%s please\nSAY answer-%s' % (w2, w2))
        table.check('title of a session begun without a message', p, 'running', lambda: go(id2, w2)); rig.settled(id2)
        # Killed before the answer: titled by the next engine from the chat.
        w3 = p + '-killed'
        id3 = rig.launch(p, 'question-%s please\nSLOW 5\nSAY answer-%s' % (w3, w3), autoTitle=True)
        time.sleep(3); rig.kill(); time.sleep(6); rig.start()
        table.check('title after an engine kill in the first turn', p, 'restarted', lambda: go(id3, w3))
        for i in (id, id2, id3): rig.end(i)


def jobs():
    for p in HUB:
        spawn = {'cwd': rig.project, 'provider': p, 'prompt': 'TOOL echo $((1000+3))-ran\nSAY job-said-' + p, 'permissionMode': 'bypassPermissions'}
        if p == 'acp': spawn['acpAgent'] = 'oc'
        def make(prompt=None):
            job = rig.bus('jobs.upsert', {'name': 'job-' + p, 'enabled': True, 'trigger': {'kind': 'manual'}, 'action': {'kind': 'spawn', 'spawn': dict(spawn, **({'prompt': prompt} if prompt else {}))}})
            return (job.get('job') or job)['id']
        def output(id, word, wait=90):
            def look():
                runs = rig.bus('jobs.history', {'id': id}); runs = runs if isinstance(runs, list) else runs.get('runs', runs)
                return holds(runs, word, '"ok"')
            return until(look, wait)
        try: id = make()
        except Refused as e: table.check("a job's run output", p, 'running', lambda: (False, e)); continue
        rig.bus('jobs.run', {'id': id})
        table.check("a job's run output", p, 'running', lambda: output(id, 'job-said-' + p))
        late = make('SLOW 6\nSAY late-job-' + p)
        rig.bus('jobs.run', {'id': late}); time.sleep(4); rig.kill(); time.sleep(6); rig.start()
        table.check("a job's run output, engine killed in the run", p, 'restarted', lambda: output(late, 'late-job-' + p))


def board_of(chat):
    """The card native and /m-next make of a finished publish_board call."""
    for call in chat:
        if call['kind'] == 'tool_use' and call['name'].endswith('publish_board'):
            said = next((i['content'] for i in chat if i['kind'] == 'tool_result' and i['tool_use_id'] == call['id']), '')
            id = re.search(r'id: ([0-9a-f]{32})', said if isinstance(said, str) else json.dumps(said).replace('\\n', '\n'))
            return dict(id=id and id.group(1), summary=(call.get('input') or {}).get('summary'), said=str(said)[:300])


def boards():
    ids, cards = {}, {}
    page = {'title': 'Coverage', 'kind': 'report', 'summary': 'one sentence', 'html': '<h2>Part</h2><p>mango-board</p>'}
    for p in HUB_TOOLS:
        ids[p] = rig.launch(p, 'CALL publish_board %s\nSAY published-it' % json.dumps(page)); settled_with(ids[p], 'published-it')
    for phase in ('running', 'restarted', 'stopped', 'stopped+up'):
        if phase == 'stopped':
            for i in ids.values(): rig.end(i)
        elif phase != 'running': rig.restart(); time.sleep(3)
        for p, id in ids.items():
            card = board_of(rig.items(id)) or {}
            table.check("the board's card: the board", p, phase, lambda: (bool(card.get('id')), card))
            table.check("the board's card: its summary", p, phase, lambda: (card.get('summary') == 'one sentence', card))
            if phase in ('running', 'restarted') and card.get('id'):
                table.check('read_board by its agent', p, phase, lambda: holds(tool_said(shot(rig, id, 'CALL read_board ' + json.dumps({'id': card['id']}))), 'mango-board'))


def push():
    rig.stop(); rig.phone = Phone(rig.root); rig.start()
    rig.bus('push.subscribe', dict(rig.phone.subscription(), prefs={'finished': True, 'finishedAfterSec': 0, 'preview': True, 'needs': True, 'ended': True}))
    table.check('a push arrives at all', 'any', 'running', lambda: (rig.bus('push.test', {}) or True) and until(lambda: (any(not g.get('error') for g in rig.phone.got), rig.phone.got), 15))
    for p in PROVIDERS:
        id = rig.launch(p, 'SLOW 3\nSAY landed-with-' + p)
        def landed():
            got = until(lambda: next((g for g in rig.phone.got if g.get('sessionId') == id), None), 40)
            return (bool(got), 'nothing: %s' % rig.phone.got[-3:]) if not got else holds(got, 'landed', 'landed-with-' + p)
        settled_with(id, 'landed-with-' + p)
        table.check('push "landed" carries the reply', p, 'running', landed); rig.end(id)


def mentions():
    """The line native adds to a message that names a session, followed by the agent."""
    line = '[Session: "Old work" (%s, in "%s", on this hub, id %s). To read its conversation, call the get_conversation tool with sessionId "%s".]'
    ids = {}
    for p in PROVIDERS: ids[p] = rig.launch(p, 'TOOL echo $((1000+5))-ran\nSAY mentioned-' + p)
    for p, id in ids.items(): settled_with(id, 'mentioned-' + p)
    asking = {p: rig.launch(p, 'SAY ready') for p in HUB_TOOLS}
    for id in asking.values(): settled_with(id, 'ready')
    for phase in ('running', 'stopped', 'stopped+up'):
        if phase == 'stopped':
            for i in ids.values(): rig.end(i)
        if phase == 'stopped+up': rig.restart(); time.sleep(3)
        rows = {r['sessionId']: r for r in rig.bus('sessions.snapshots', {})}
        for p, id in ids.items():
            # Native lists it unless a stopped one says neverWritten.
            table.check('a mention offers the session', p, phase, lambda: (id in rows and not rows[id].get('neverWritten'), 'row: %s' % rows.get(id, 'none')))
        for by, asker in asking.items():
            for p, id in ids.items():
                call = 'CALL get_conversation ' + json.dumps({'sessionId': id})
                table.check('a mention is read [by %s]' % by, p, phase, lambda: holds(tool_said(shot(rig, asker, call + '\n\n' + line % (p, rig.project, id, id))), '1005-ran', 'mentioned-' + p))


def events():
    """A job that starts when a session in its folder has finished: it is given
    the session's last reply, 2 to 3 minutes after the turn."""
    other = rig.root + '/project2'; subprocess.run(['cp', '-r', rig.project, other], check=True)
    for cwd in (rig.project, other):
        rig.bus('jobs.upsert', {'name': 'on finish', 'enabled': True, 'trigger': {'kind': 'event', 'event': 'session-finished'},
                                'action': {'kind': 'spawn', 'spawn': {'cwd': cwd, 'provider': 'claude', 'prompt': 'Look at it.', 'permissionMode': 'bypassPermissions'}}})
    time.sleep(35)      # it first notes what is there
    ids = {p: rig.launch(p, 'SAY finished-with-' + p, cwd=rig.project if n < 4 else other) for n, p in enumerate(PROVIDERS)}
    for p, id in ids.items(): settled_with(id, 'finished-with-' + p)
    for p in ('codex', 'pi', 'acp'): rig.end(ids[p])
    time.sleep(1); rig.restart()
    # `at once` lets three run together, so a later one waits for a look more.
    for p, id in ids.items():
        phase = 'stopped+up' if p in ('codex', 'pi', 'acp') else 'restarted'
        table.check('"session finished" gives the reply', p, phase, lambda: until(lambda: (any('Look at it.' in t and 'finished-with-' + p in t for q in rig.requests() for role, t in q['turns'] if role == 'user'), 'no such prompt; ' + json.dumps(rig.bus('jobs.list', {}))[:900]), 330))


if __name__ == '__main__':
    try:
        rig.start()
        for part in parts: globals()[part]()
        table.save(rig)
    finally: rig.close()
