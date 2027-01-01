#!/usr/bin/env python3
"""Every read of a chat, for one provider, with its agent running, stopped and
after the engine was killed and started again. Prints one line a check and
writes them to <rig>/matrix.json.   matrix.py <provider> [transport]"""
import os, sys, threading
from rig import *

provider = sys.argv[1]
transport = sys.argv[2] if len(sys.argv) > 2 else None
name = provider + ('-' + transport if transport else '')
fixed = STANDIN and provider in ('copilot', 'opencode', 'pi')  # says the words of agents.py, not ours
if STANDIN: name += '-standin'
rig = Rig('matrix-' + name)
A = lambda n: 't%d-b40' % n if fixed else 'answer-%d-kiwi' % n
RAN = lambda n: 'out-%d' % n if fixed else '%d-ran' % (1000 + n)
FOUND = 1 if fixed else 2  # a question of ours holds the answer's words too
results = []


def check(phase, what, run):
    start = time.time()
    try:
        said = run()
        ok, why = (said if isinstance(said, tuple) else (bool(said), '' if said else 'false'))
    except Exception as e:
        ok, why = False, '%s: %s' % (type(e).__name__, e)
    results.append(dict(provider=name, phase=phase, what=what, ok=bool(ok), why=str(why)[:600], s=round(time.time() - start, 1)))
    print('%-4s %-11s %-13s %-34s %s' % ('ok' if ok else 'FAIL', name, phase, what, '' if ok else str(why)[:300].replace('\n', ' ')), flush=True)


def holds(value, *words):
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    missing = [w for w in words if w not in text]
    return not missing, 'without %s: %s' % (missing, text[:400])


def lacks(value, *words):
    text = value if isinstance(value, str) else json.dumps(value)
    there = [w for w in words if w in text]
    return not there, 'has %s' % there


def reads(phase, id, turns, live):
    """Every reader that only looks."""
    last = A(turns)
    all = ['question-%d-mango' % n for n in range(1, turns + 1)] + [A(n) for n in range(1, turns + 1)]
    ran = [RAN(n) for n in range(1, turns + 1)]
    c = lambda what, run: check(phase, what, run)
    c('tool calls and results', lambda: (lambda k: (k.count('tool_use') >= turns and k.count('tool_result') >= turns, k))([i['kind'] for i in rig.items(id)]))
    engine = lambda path: rig.http('GET', '/sessions/%s%s' % (id, path))
    def once():
        chat = rig.chat(id)
        texts = [str(t) for _, t in chat]
        bad = {w: sum(w in t for t in texts) for w in all if w.startswith('question')}
        return all_once(bad)
    all_once = lambda bad: (set(bad.values()) == {1}, bad)
    c('engine conversation', lambda: holds(engine('/conversation'), *all, *ran))
    c('each question once', once)
    def order():
        text = json.dumps(rig.chat(id)); at = [text.find(w) for n in range(1, turns + 1) for w in ('question-%d-mango' % n, RAN(n))]
        return at == sorted(at) and -1 not in at, at
    c('order', order)
    def pages():
        whole = engine('/conversation')[1]; page = engine('/conversation?limit=2')[1]; got, n = page['items'], 0
        if len(got) != 2: return False, 'limit=2 gave %d' % len(got)
        while page['window_first_seq'] > page['first_seq'] and n < 99:
            page = engine('/conversation?limit=2&before=%d' % page['window_first_seq'])[1]; got = page['items'] + got; n += 1
        return got == whole['items'], '%d items in pages, %d whole; first_seq %s, window %s' % (len(got), len(whole['items']), whole.get('first_seq'), page.get('window_first_seq'))
    c('paging older', pages)
    c('engine find in chat', lambda: (lambda r: (len(r['matches']) >= FOUND, r))(engine('/find?q=' + A(1))[1]))
    c('engine search', lambda: holds(rig.http('GET', '/search?q=' + A(1))[1], id))
    c('engine transcript', lambda: holds(engine('/transcript'), A(1)) if provider == 'claude' else (engine('/transcript')[0] == 200, engine('/transcript')))
    c('engine handoff', lambda: holds(rig.http('POST', '/sessions/%s/handoff' % id, {'no_persist': True}), 'question-1-mango', last))
    c('history row', lambda: holds([r for r in rig.http('GET', '/history')[1]['sessions'] if r.get('session_id', r.get('id')) == id], 'question-1-mango'))
    b = lambda method, **p: rig.bus(method, dict({'sessionId': id}, **p))
    c('sessions.conversation', lambda: holds(b('sessions.conversation'), *all))
    c('sessions.transcript', lambda: holds(b('sessions.transcript'), *all, *ran))
    c('sessions.snapshot', lambda: holds(b('sessions.snapshot'), id))
    c('sessions.search', lambda: holds(rig.bus('sessions.search', {'query': A(1)}), id))
    c('sessions.find', lambda: (lambda r: (len(r['matches']) >= FOUND, r))(b('sessions.find', query=A(1))))
    c('sessions.history', lambda: holds(rig.bus('sessions.history', {}), id, 'question-1-mango'))
    c('sessions.history query', lambda: holds(rig.bus('sessions.history', {'query': 'question-1-mango', 'q': 'question-1-mango'}), id))
    c('sessions.forDirectory', lambda: holds(rig.bus('sessions.forDirectory', {'cwd': rig.project}), id))
    c('sessions.recent', lambda: holds(rig.bus('sessions.recent', {}), id))
    def brief():
        r = b('launch.handoffBrief'); text = open(r['path']).read(); more = r['path'][:-3] + '-transcript.md'
        return holds(text + (open(more).read() if os.path.exists(more) else ' NO TRANSCRIPT FILE'), *all)
    c('launch.handoffBrief', brief)
    m = lambda tool, **a: rig.mcp_call(tool, dict({'sessionId': id}, **a))
    c('mcp get_conversation', lambda: holds(m('get_conversation'), *all, *ran))
    c('mcp get_conversation lastMessage', lambda: holds(m('get_conversation', lastMessage=True), last))
    c('mcp get_conversation textOnly', lambda: holds(m('get_conversation', textOnly=True), *all))
    c('mcp get_conversation sinceSeq', lambda: holds(m('get_conversation', sinceSeq=engine('/conversation?limit=2')[1]['window_first_seq'] - 1), last))
    c('mcp get_transcript', lambda: holds(m('get_transcript'), *all, *ran))
    c('mcp get_snapshot', lambda: holds(m('get_snapshot'), id))
    c('mcp list_agents', lambda: holds(rig.mcp_call('list_agents', {'includeEnded': True}), id))
    c('mcp list_resumable_sessions', lambda: holds(rig.mcp_call('list_resumable_sessions', {'cwd': rig.project}), id))
    def cli(*a):
        p = rig.cli(*a); return p.stdout + p.stderr
    c('cli logs', lambda: holds(cli('logs', id), *all))
    c('cli ps --all', lambda: holds(cli('ps', '--all'), id[:8]))
    c('cli mcp read', lambda: holds(outside('read', {'id': id}), last))
    c('cli mcp read transcript', lambda: holds(outside('read', {'id': id, 'transcript': True}), *all))


def outside(tool, args, wait=60):
    """`workspacer mcp` over stdio, as a Claude Code Workspacer did not start."""
    p = subprocess.Popen(rig.command('mcp'), env=rig.env(), cwd=rig.project, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    threading.Timer(wait, p.kill).start()
    def post(v, answer=True):
        p.stdin.write(json.dumps(dict(v, jsonrpc='2.0')) + '\n'); p.stdin.flush()
        while answer:
            line = p.stdout.readline()
            if not line: return {'ended': p.stderr.read()}
            r = json.loads(line)
            if r.get('id') == v['id']: return r
    try:
        post({'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'o', 'version': '1'}}})
        post({'method': 'notifications/initialized'}, False)
        return post({'id': 2, 'method': 'tools/call', 'params': {'name': tool, 'arguments': args}})
    finally: p.kill()


# The output (1001-ran) is nowhere in the question, so only a saved result has it.
def ask(n): return 'question-%d-mango\nTOOL echo $((1000+%d))-ran\nSAY answer-%d-kiwi' % (n, n, n)


def main():
    rig.start()
    more = {'transport': transport} if transport else {}
    id = rig.launch(provider, ask(1), **more)
    check('running', 'first answer', lambda: (rig.has(id, A(1)), rig.chat(id)))
    rig.settled(id); rig.say(id, ask(2))
    check('running', 'second answer', lambda: (rig.has(id, A(2)), rig.chat(id)))
    rig.settled(id); reads('running', id, 2, True)
    rig.kill(); rig.start()
    check('killed+up', 'is there and running', lambda: (rig.settled(id) and rig.row(id).get('mode') != 'stopped', rig.row(id).get('mode')))
    reads('killed+up', id, 2, True)
    rig.say(id, ask(3))
    check('killed+up', 'goes on', lambda: (rig.has(id, A(3)), rig.chat(id)[-4:]))
    rig.settled(id); rig.end(id); time.sleep(1)
    reads('stopped', id, 3, False)
    rig.kill(); rig.start()
    reads('stopped+up', id, 3, False)
    # What is left to read when the provider's own files are gone: the saved chat.
    rig.kill()
    for own in ('.claude/projects', '.codex/sessions', '.codex/archived_sessions', '.copilot', '.local/share/opencode', '.pi/agent/sessions', '.agy-stand-in'):
        shutil.rmtree(rig.home + '/' + own, ignore_errors=True)
    rig.start()
    reads('files gone', id, 3, False)
    json.dump(results, open(rig.root + '/matrix.json', 'w'), indent=1)
    bad = [r for r in results if not r['ok']]
    print('%s: %d checks, %d failed' % (name, len(results), len(bad)))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
