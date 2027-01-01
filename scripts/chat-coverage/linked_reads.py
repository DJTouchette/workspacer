#!/usr/bin/env python3
"""Reads machine B's chats from machine A, over the link: B's agents running,
stopped, after B's engine was killed, after A's was, and with B down.
linked_reads.py [provider ...]"""
from linked_lib import *

providers = sys.argv[1:] or PROVIDERS
pair = Pair('reads-' + providers[0]); a, b = pair.a, pair.b
check = Checks('reads-' + '-'.join(providers))
ids, turns = {}, {}


def far(method, **p): return a.bus('hub:b/' + method, p)
def tool(name, **p): return a.mcp_call(name, dict(p, hub='b'))


def holds_ran(value, n):
    ok, why = whole(value, n)
    return (ok, why) if not ok else holds(value, '1001-ran')


def reads(phase, few=False):
    for provider, id in ids.items():
        n = turns[id]; last = 'answer-%d-kiwi' % n
        c = lambda what, run: check(what, run, provider, phase)
        c('conversation', lambda: holds_ran(far('sessions.conversation', sessionId=id), n))
        def same():
            here, there = far('sessions.conversation', sessionId=id)['items'], b.items(id)
            return here == there, '%d items over the link, %d there' % (len(here), len(there))
        c('conversation = as on B', same)
        def pages():
            whole = far('sessions.conversation', sessionId=id); page = far('sessions.conversation', sessionId=id, limit=2); got, times = page['items'], 0
            if len(got) != 2: return False, 'limit=2 gave %d' % len(got)
            while page['window_first_seq'] > page['first_seq'] and times < 99:
                page = far('sessions.conversation', sessionId=id, limit=2, beforeSeq=page['window_first_seq']); got = page['items'] + got; times += 1
            return got == whole['items'], '%d in pages, %d whole' % (len(got), len(whole['items']))
        c('paging older', pages)
        def since():
            page = far('sessions.conversation', sessionId=id, limit=1)
            return holds(far('sessions.conversation', sessionId=id, sinceSeq=page['window_first_seq'] - 1), last)
        c('sinceSeq (as the app polls)', since)
        c('find', lambda: holds(unasked(far('sessions.find', sessionId=id, query='answer-1-kiwi')), 'answer-1-kiwi'))
        c('transcript', lambda: whole(far('sessions.transcript', sessionId=id), n))
        c('mcp get_conversation', lambda: whole(tool('get_conversation', sessionId=id)[1], n))
        c('mcp get_conversation lastMessage', lambda: holds(tool('get_conversation', sessionId=id, lastMessage=True), last))
        c('mcp get_transcript', lambda: whole(tool('get_transcript', sessionId=id)[1], n))
        c('mcp list_agents', lambda: holds(a.mcp_call('list_agents', {'includeEnded': True})[1], id, '"hub":"b"'))
        if few: continue
        c('snapshot', lambda: holds(far('sessions.snapshot', sessionId=id), id))
        c('mcp get_snapshot', lambda: holds(tool('get_snapshot', sessionId=id), id))
        c('mcp get_conversation textOnly', lambda: whole(tool('get_conversation', sessionId=id, textOnly=True)[1], n))
        c('hub:b search', lambda: holds(far('sessions.search', query='answer-1-kiwi'), id))
        c('hub:b history', lambda: holds(far('sessions.history'), id))
        c('hub:b history query', lambda: holds(far('sessions.history', query='question-1-mango'), id))
        c('hub:b recent', lambda: holds(far('sessions.recent'), id))
        c('hub:b forDirectory', lambda: holds(far('sessions.forDirectory', cwd=b.project), id))
        def brief():
            r = far('launch.handoffBrief', sessionId=id); text = open(r['path']).read(); more = r['path'][:-3] + '-transcript.md'
            if not r['path'].startswith(b.root): return False, 'path not on B: ' + r['path']
            return whole(text + (open(more).read() if os.path.exists(more) else ' NO TRANSCRIPT FILE'), n)
        c('handoff brief (written on B)', brief)
        c('checkpoints', lambda: (isinstance(far('sessions.checkpoints', sessionId=id), (dict, list)), 'x'))


def own_reach(phase):
    """What A's own search, History and lists cover of B, and whether they say so."""
    id = next(iter(ids.values()))
    for method, p in (('sessions.search', {'query': 'answer-1-kiwi'}), ('sessions.history', {}), ('sessions.recent', {}), ('sessions.forDirectory', {'cwd': b.project})):
        r = a.bus(method, p); check.note('A alone: ' + method, {'has B': any(i in json.dumps(r) for i in ids.values()), 'keys': sorted(r) if isinstance(r, dict) else 'list of %d' % len(r), 'answer': json.dumps(r)[:300]}, '', phase)
    check.note('A alone: mcp list_resumable_sessions', a.mcp_call('list_resumable_sessions', {'cwd': b.project})[1][:300], '', phase)
    p = a.cli('ps', '--all'); check.note('A alone: workspacer ps --all', p.stdout[:600] + p.stderr[:200], '', phase)
    p = a.cli('logs', id); check.note('A alone: workspacer logs <B id>', (p.returncode, p.stdout[:300], p.stderr[:300]), '', phase)


def say(provider, id, phase, how='bus'):
    n = turns[id] = turns[id] + 1
    def run():
        if how == 'mcp':
            bad, text = tool('send_message', sessionId=id, text=ask(n))
            if bad: return False, text
        else: far('sessions.sendMessage', sessionId=id, text=ask(n))
        return bool(until(lambda: whole(far('sessions.conversation', sessionId=id), n)[0], 90)), b.chat(id)[-3:]
    if not check('message from A answered (%s)' % how, run, provider, phase): turns[id] -= 1
    b.settled(id)


def main():
    pair.start()
    ear, chats = Ear(a, 'sessions.*'), None
    for provider in providers:
        id = b.launch(provider, ask(1)); ids[provider] = id; turns[id] = 1
        check('first answer', lambda: (b.has(id, 'answer-1-kiwi'), b.chat(id)), provider, 'running'); b.settled(id)
    chats = Ear(a, *['sessions.conversation.' + i for i in ids.values()])
    time.sleep(1)
    for provider, id in ids.items():
        ear.heard.clear(); say(provider, id, 'running', 'mcp')
        rows = until(lambda: [e for e in ear.heard if e.get('hub') == 'b' and (e.get('data') or {}).get('sessionId') == id], 5)
        check('live row events on A', lambda: (bool(rows), 'heard %s' % [e.get('type') for e in ear.heard][:10]), provider, 'running')
    check.note('live chat events on A (by design none)', [e.get('type') for e in chats.heard][:5], '', 'running')
    reads('running'); own_reach('running')

    b.kill(); b.start(); pair.linked()
    for provider, id in ids.items(): b.settled(id)
    reads('B restarted', few=True)
    for provider, id in ids.items(): say(provider, id, 'B restarted')
    a.kill(); a.start(); pair.linked(); reads('A restarted', few=True)

    for provider, id in ids.items():
        check('stop from A', lambda: (far('sessions.signal', sessionId=id, signal='SIGTERM') is not False and bool(until(lambda: b.row(id).get('mode', 'stopped') == 'stopped', 30)), b.row(id).get('mode')), provider, 'stopped')
    time.sleep(1); reads('stopped')
    b.kill(); b.start(); pair.linked(); reads('stopped+B restart')
    own_reach('stopped+B restart')

    # An open read, and the lists, when B is away.
    b.kill(); time.sleep(1)
    id = next(iter(ids.values()))
    for method, p in (('sessions.conversation', {'sessionId': id}), ('sessions.find', {'sessionId': id, 'query': 'x'})):
        start = time.time()
        try: said_ = far(method, **p)
        except Exception as e: said_ = str(e)
        check.note('B down: hub:b/' + method, '%.1fs %s' % (time.time() - start, json.dumps(said_)[:400]), '', 'B down')
    start = time.time(); check.note('B down: mcp get_conversation', '%s %.1fs' % (tool('get_conversation', sessionId=id), time.time() - start), '', 'B down')
    start = time.time(); r = a.mcp_call('list_agents', {'includeEnded': True})
    check.note('B down: mcp list_agents', '%.1fs %s' % (time.time() - start, r[1][:800]), '', 'B down')
    check.note('B down: federation.peers', a.bus('federation.peers'), '', 'B down')
    b.start(); pair.linked(); reads('B back', few=True)

    # A stopped session of B, gone on with from A.
    for provider, id in ids.items():
        try: r = far('sessions.sendMessage', sessionId=id, text='SAY too-late-%s' % provider)
        except Exception as e: r = str(e)
        check.note('plain message to the stopped session', json.dumps(r)[:400], provider, 'stopped')
        n = turns[id] + 1
        def again():
            r = far('launch.spawn', provider=provider, cwd=b.project, resumeSessionId=id, skipPermissions=True, message=ask(n), **({'acpAgent': 'oc'} if provider == 'acp' else {}))
            new = r.get('sessionId')
            got = until(lambda: whole(far('sessions.conversation', sessionId=new), n)[0], 90)
            text = json.dumps(far('sessions.conversation', sessionId=new)); ids[provider] = new; turns[new] = n
            ok, why = whole(text, n); return bool(got) and ok and new == id, 'same id: %s; %s' % (new == id, why)
        if check('resume from A with a message', again, provider, 'resumed'):
            b.settled(id); reads_one = ids; check('conversation after resume = as on B', lambda: (far('sessions.conversation', sessionId=id)['items'] == b.items(id), 'differ'), provider, 'resumed')
    for provider, id in ids.items():
        if b.row(id).get('mode') != 'stopped': b.end(id)
    for provider, id in ids.items():
        def gone():
            r = far('sessions.forget', sessionId=id)
            left = until(lambda: id not in [x['sessionId'] for x in far('sessions.history')['sessions']], 10)
            try: text = json.dumps(far('sessions.conversation', sessionId=id))
            except Exception as e: text = str(e)
            return bool(left) and 'answer-1-kiwi' not in text, '%s; %s' % (json.dumps(r)[:300], text[:300])
        check('delete from A', gone, provider, 'deleted')
    check.save()


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
