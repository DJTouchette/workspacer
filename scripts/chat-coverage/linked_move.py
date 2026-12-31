#!/usr/bin/env python3
"""Moves sessions between two linked machines, both ways, running, stopped and
after a restart.   linked_move.py [provider ...]"""
from linked_lib import *

providers = sys.argv[1:] or PROVIDERS
pair = Pair('move-' + providers[0]); a, b = pair.a, pair.b
check = Checks('move-' + '-'.join(providers))


def moved(id, way, provider, phase, brief='digest', **more):
    """Moves `id` (`to` b from a, or `from` b to a), driven at a."""
    src, dst = (a, b) if way == 'to' else (b, a)
    params = dict({'sessionId': id, way: 'b', 'brief': brief, 'project': dst.project, 'fullAccess': True}, **more)
    before = src.items(id); label = '%s %s' % ('A to B' if way == 'to' else 'B to A', brief)
    try: said_ = a.bus('sessions.moveCheck', params)
    except Exception as e:
        check.note('moveCheck refused, ' + label, str(e), provider, phase); return None
    check.note('moveCheck notes, ' + label, {k: said_.get(k) for k in ('project', 'permissionMode', 'fullAccessNow', 'fullAccess', 'notes')}, provider, phase)
    seen = len(dst.requests()); move = a.bus('sessions.move', params)['moveId']
    row = lambda: next(m for m in a.bus('sessions.moves')['moves'] if m['moveId'] == move)
    until(lambda: row()['state'] in ('done', 'stopped', 'cancelled'), 90)
    r = row(); new = r.get('newSessionId')
    if not check('move done, ' + label, lambda: (r['state'] == 'done', r), provider, phase): return None
    check('new agent answered, ' + label, lambda: (bool(until(lambda: any(i['kind'] == 'assistant_text' for i in dst.items(new)), 60)), dst.chat(new)), provider, phase)
    dst.settled(new)
    first = json.dumps(dst.items(new)[:1], ensure_ascii=False)
    check('new agent was given the earlier chat, ' + label, lambda: whole(first, 2) if brief == 'digest' else holds(first, 'agent-wrote-this' if brief == 'agent' else 'model-wrote-this'), provider, phase)
    check.note('first message, ' + label, dst.items(new)[0].get('text', '')[:6000] if dst.items(new) else '', provider, phase)
    lost = [w.rstrip('.,;:)') for w in dst.items(new)[0].get('text', '').replace('`', ' ').split() if w.startswith(src.root) and ('handoff' in w or 'transcript' in w)] if dst.items(new) else []
    check('names no file only the source has, ' + label, lambda: (not lost, lost), provider, phase)
    asked = [t for q in dst.requests(seen) for role, t in q['turns'] if role == 'user']
    if provider != 'antigravity': check('the model got it, ' + label, lambda: holds('\n'.join(asked), {'digest': 'question-1-mango', 'agent': 'agent-wrote-this', 'summary': 'model-wrote-this'}[brief]), provider, phase)
    check('source chat unchanged, ' + label, lambda: (src.items(id)[:len(before)] == before, '%d, was %d' % (len(src.items(id)), len(before))), provider, phase)
    get = lambda rig, i: rig.bus('sessions.snapshot', {'sessionId': i})
    check.note('marks, ' + label, {'source continuedOn': rowof(src, id).get('continuedOn'), 'target movedFrom': rowof(dst, new).get('movedFrom'), 'target continuesFrom': rowof(dst, new).get('continuesFrom')}, provider, phase)
    check('source marked with where it went on, ' + label, lambda: (new in json.dumps(rowof(src, id).get('continuedOn') or ''), rowof(src, id).get('continuedOn')), provider, phase)
    dst.bus('sessions.sendMessage', {'sessionId': new, 'text': 'SAY goes-on-there'})
    check('new session goes on, ' + label, lambda: (dst.has(new, 'goes-on-there'), dst.chat(new)[-3:]), provider, phase)
    dst.settled(new)
    return new


def rowof(rig, id):
    rows = rig.bus('sessions.snapshots', {'includeEnded': True})
    rows = rows if isinstance(rows, list) else rows.get('sessions', [])
    return next((r for r in rows if r.get('sessionId') == id), {})


def two(rig, provider):
    # Said twice: with skipPermissions alone Antigravity's row says that it asks.
    more = {'permissionMode': 'bypassPermissions'} if provider == 'antigravity' else {}
    id = rig.launch(provider, ask(1), **more); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    rig.say(id, ask(2))
    rig.has(id, 'answer-2-kiwi'); rig.settled(id); return id


def main():
    pair.start(); pair.known()
    for provider in providers:
        there, here = two(b, provider), two(a, provider)
        came = moved(there, 'from', provider, 'running')
        went = moved(here, 'to', provider, 'running')
        if came and provider != 'antigravity': moved(two(b, provider), 'from', provider, 'running', brief='agent')
        if came: moved(two(b, provider), 'from', provider, 'running', brief='summary')
        b.end(there); a.end(here)
        moved(there, 'from', provider, 'stopped'); moved(here, 'to', provider, 'stopped')
        third = two(b, provider); b.end(third)
        fourth = two(b, provider)
        b.kill(); b.start(); pair.linked(); b.settled(fourth)
        moved(third, 'from', provider, 'stopped+restart')
        moved(fourth, 'from', provider, 'running+restart')
        if came: check('chat of the moved session after restart', lambda: whole(b.bus('sessions.conversation', {'sessionId': there}), 2), provider, 'stopped+restart')
        for rig in (a, b):
            for r in rig.bus('sessions.snapshots'):
                if r.get('mode') != 'stopped' and r['sessionId']: rig.end(r['sessionId'])


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
