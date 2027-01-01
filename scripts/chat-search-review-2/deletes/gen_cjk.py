#!/usr/bin/env python3
"""gen.py of round 1, and every chat under 250 also says 8 characters of its own. Make a data folder with many saved chats, to measure search with.

  gen.py saved OUT [--chats 2000] [--mb 1000] [--seed 1]
      OUT/data/{state.db,chats.db} must exist, empty, as an engine made them
      (start one on the folder once): this fills them with chats of every provider.
  gen.py files OUT [--chats 2000] [--mb 1000]
      The same folder, but Claude and Codex sessions only known to state.db, with
      their transcripts below OUT/.claude and OUT/.codex: what an upgrade from a
      version without saved chats finds.

The text is drawn from this repository's prose and code. Needles for checks:
every chat N says `needleN` in one user message and `answerN` in one reply, and
toolonlyN only in a tool's output.
"""
import argparse, glob, json, os, random, re, sqlite3, time, uuid

ROOT = os.environ.get('GEN_ROOT', '/tmp/claude-0/s/685939380405/scratchpad/w/head')
PROVIDERS = [('claude', 45), ('codex', 25), ('opencode', 8), ('pi', 7), ('copilot', 6), ('antigravity', 5), ('acp', 4)]
OTHER = ['これは検索の試験です。', 'Füße größer straße café naïve', 'Поиск по чатам работает.', '검색이 잘 됩니다', '🎉 done ✅', 'ΣΊΣΥΦΟΣ']
DAY = 86_400_000
cjk = lambda n: ''.join(chr(0x20000 + 8 * n + i) for i in range(8)) if n < 250 else 'x'


def corpus():
    prose, code = [], []
    for path in glob.glob(ROOT + '/**/*.md', recursive=True):
        if '/target/' not in path and '/node_modules/' not in path:
            prose += [s for s in re.split(r'(?<=[.!?])\s+|\n\n+', open(path, errors='ignore').read()) if 20 < len(s) < 600]
    for path in (glob.glob(ROOT + '/services/**/src/**/*.rs', recursive=True) + glob.glob(ROOT + '/apps/**/src/**/*.rs', recursive=True))[:900]:
        code += open(path, errors='ignore').read().splitlines()
    return prose, [line for line in code if line.strip()]


class Text:
    def __init__(self, rng):
        self.r = rng
        self.prose, self.code = corpus()

    def word(self):
        r = self.r
        return r.choice([lambda: '%x' % r.getrandbits(32), lambda: str(r.randrange(100000)),
                         lambda: 'src/%s_%d.rs:%d' % (r.choice(['store', 'bus', 'chat', 'view']), r.randrange(500), r.randrange(3000)),
                         lambda: 'PR #%d' % r.randrange(5000)])()

    def say(self, size):
        out, n = [], 0
        while n < size:
            roll = self.r.random()
            if roll < .8:
                s = self.r.choice(self.prose)
            elif roll < .93:
                at = self.r.randrange(len(self.code) - 8)
                s = '```rust\n' + '\n'.join(self.code[at:at + 6]) + '\n```'
            elif roll < .98:
                s = 'See `%s` and %s.' % (self.word(), self.word())
            else:
                s = self.r.choice(OTHER)
            out.append(s)
            n += len(s)
        return ' '.join(out)

    def output(self, size):
        out, n = [], 0
        while n < size:
            at = self.r.randrange(len(self.code) - 60)
            s = '\n'.join(self.code[at:at + 50])
            out.append('%6d\t%s' % (self.r.randrange(9999), s))
            n += len(s)
        return '\n'.join(out)[:int(size) + 200]


def iso(ms):
    return time.strftime('%Y-%m-%dT%H:%M:%S', time.gmtime(ms / 1000)) + '.%03dZ' % (ms % 1000)


def steps(text, rng, budget, n):
    """Turns of a chat as (kind, body without time, source) until it has `budget` bytes."""
    used, turn = 0, 0
    while used < budget or turn == 0:
        turn += 1
        uid = str(uuid.UUID(int=rng.getrandbits(128)))
        prompt = text.say(min(4000, rng.lognormvariate(4.8, 1)))
        if turn == 1:
            prompt = 'needle%d %s %s' % (n, cjk(n), prompt)
        used += len(prompt)
        yield 'user_message', {'text': prompt, 'uuid': uid}, 'u:' + uid
        for step in range(max(1, int(rng.lognormvariate(1.5, .8)))):
            mid = 'msg_%024x' % rng.getrandbits(96)
            if rng.random() < .25:
                body = text.say(rng.lognormvariate(5, .8))
                used += len(body)
                yield 'reasoning', {'item_id': mid, 'text': body}, 'k:' + mid
            body = text.say(rng.lognormvariate(5.3, .9))
            if turn == 1 and step == 0:
                body = 'answer%d %s %s' % (n, cjk(n), body)
            used += len(body)
            yield 'assistant_text', {'text': body, 'message_id': mid}, 'm:' + mid
            call = 'toolu_%024x' % rng.getrandbits(96)
            command = rng.choice(text.code).strip()
            yield 'tool_use', {'id': call, 'name': rng.choice(['Bash', 'Read', 'Edit', 'Grep']), 'input': {'command': command}}, 't:' + call
            out = text.output(min(100_000, rng.lognormvariate(8, 1.2)))
            if turn == 1 and step == 0:
                out += ' toolonly%d' % n
            used += len(out)
            yield 'tool_result', {'tool_use_id': call, 'content': out, 'is_error': rng.random() < .05}, 'r:' + call
        last = text.say(rng.lognormvariate(6.3, .7))
        used += len(last)
        mid = 'msg_%024x' % rng.getrandbits(96)
        yield 'assistant_text', {'text': last, 'message_id': mid}, 'm:' + mid
        if turn % 7 == 0:
            yield 'slash_command', {'name': 'compact', 'args': ''}, None
            yield 'compaction', {'trigger': 'manual', 'pre_tokens': 150000, 'post_tokens': 9000}, None


def sizes(rng, chats, total):
    """A few very long chats, many short ones, `total` bytes together."""
    raw = [rng.lognormvariate(0, 1.3) for _ in range(chats)]
    raw[0] = sum(raw) * .03
    raw[1] = sum(raw) * .02
    scale = total / sum(raw)
    return [s * scale for s in raw]


def session_row(state, sid, provider, cwd, created, updated, first, prompts, path=None):
    have = [r[1] for r in state.execute('PRAGMA table_info(sessions)')]
    row = dict(id=sid, name=first[:40], project=os.path.basename(cwd), cwd=cwd, worktree_path=cwd, state='stopped',
               created_at=created // 1000, last_event_at=updated // 1000, provider=provider, transport='stream', title=first[:60],
               first_prompt=first[:200], user_prompt_count=prompts, ended_at=updated // 1000, stop_reason='exited', transcript_path=path)
    row = {k: v for k, v in row.items() if k in have}
    state.execute('INSERT INTO sessions (%s) VALUES (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values()))


def main():
    p = argparse.ArgumentParser()
    p.add_argument('kind', choices=['saved', 'files'])
    p.add_argument('out')
    p.add_argument('--chats', type=int, default=2000)
    p.add_argument('--mb', type=int, default=1000)
    p.add_argument('--long', default='', help='chats of this many items, as 20000,60000, before the others')
    p.add_argument('--seed', type=int, default=1)
    a = p.parse_args()
    out = os.path.abspath(a.out)
    rng = random.Random(a.seed)
    text = Text(rng)
    state = sqlite3.connect(out + '/data/state.db')
    state.execute('PRAGMA secure_delete=ON')  # as the engine does: no copies of moved rows
    now = int(time.time() * 1000)
    said = total = items = 0
    if a.kind == 'saved':
        db = sqlite3.connect(out + '/data/chats.db')
        db.execute('PRAGMA synchronous=OFF')
        db.execute('PRAGMA secure_delete=ON')
    names, weights = zip(*(PROVIDERS if a.kind == 'saved' else PROVIDERS[:2]))
    for n, budget in enumerate(sizes(rng, a.chats, a.mb * 1e6)):
        sid = str(uuid.UUID(int=rng.getrandbits(128), version=4))
        provider = names[n % len(names)] if n < 2 * len(names) else rng.choices(names, weights)[0]
        cwd = '/work/project-%d' % (n % 40)
        # Used over a year, more of them lately.
        updated = now - 3_600_000 - int(DAY * 365 * rng.random() ** 2)
        if n < 2:
            updated = now - 3_600_000
        longs = [int(x) for x in a.long.split(',') if x]
        if n < len(longs):
            updated, provider = now - 3_600_000, 'copilot'  # its stand-in can go on with any chat
            chat = []
            while len(chat) < longs[n]:
                chat += list(steps(text, rng, 3e6, n if not chat else 900_000 + len(chat)))
            chat = chat[:longs[n]]
        else:
            chat = list(steps(text, rng, budget, n))
        created = updated - 1000 * len(chat)
        prompts = [b['text'] for k, b, _ in chat if k == 'user_message']
        path = None
        if a.kind == 'files':
            path = write_file(out, provider, sid, cwd, chat, created)
        else:
            agents = [('', chat)]
            if provider in ('claude', 'codex') and rng.random() < .25:
                agents += [('agent-%d-%d' % (n, m), list(steps(text, rng, 20_000, 100_000 + n * 10 + m))) for m in range(rng.randrange(1, 4))]
            for agent, rows in agents:
                cur = db.execute('INSERT INTO chats (session_id,agent_id,provider,cwd,seq,revision,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?)',
                                 (sid, agent, provider, cwd, len(rows), len(rows), created, updated))
                put = []
                for ix, (kind, body, source) in enumerate(rows, 1):
                    at = iso(created + ix * 1000)
                    data = json.dumps({**body, 'timestamp': at}, ensure_ascii=False, separators=(',', ':'))
                    total += len(data)
                    if kind in ('user_message', 'assistant_text', 'slash_command'):
                        said += len(data)
                    put.append((cur.lastrowid, ix, ix, kind, at, data, source))
                items += len(put)
                db.executemany('INSERT INTO items (chat,id,seq,kind,at,body,source) VALUES (?,?,?,?,?,?,?)', put)
            if n % 50 == 49:
                db.commit()
        session_row(state, sid, provider, cwd, created, updated, prompts[0], len(prompts), path)
    state.commit()
    if a.kind == 'saved':
        db.commit()
        db.execute('PRAGMA wal_checkpoint(TRUNCATE)')
        print('items', items, 'bytes', total, 'said', said)
        print(db.execute('SELECT provider, agent_id != "", COUNT(*) FROM chats GROUP BY 1, 2').fetchall())


def write_file(out, provider, sid, cwd, chat, created):
    at = lambda ix: iso(created + ix * 1000)
    rows, tip = [], None
    if provider == 'claude':
        path = '%s/.claude/projects/%s/%s.jsonl' % (out, re.sub('[^a-zA-Z0-9]', '-', cwd), sid)
        for ix, (kind, b, _) in enumerate(chat):
            if kind == 'user_message':
                message, type_ = {'role': 'user', 'content': b['text']}, 'user'
            elif kind == 'tool_result':
                message, type_ = {'role': 'user', 'content': [{'type': 'tool_result', 'tool_use_id': b['tool_use_id'], 'content': b['content'], 'is_error': b['is_error']}]}, 'user'
            elif kind in ('assistant_text', 'reasoning', 'tool_use'):
                block = {'assistant_text': lambda: {'type': 'text', 'text': b['text']}, 'reasoning': lambda: {'type': 'thinking', 'thinking': b['text']},
                         'tool_use': lambda: {'type': 'tool_use', 'id': b['id'], 'name': b['name'], 'input': b['input']}}[kind]()
                message, type_ = {'id': b.get('message_id') or b.get('item_id') or 'msg_' + b['id'], 'type': 'message', 'role': 'assistant', 'model': 'claude-stand-in',
                                  'content': [block], 'usage': {'input_tokens': 9, 'output_tokens': 9}}, 'assistant'
            else:
                continue
            id = b.get('uuid') or str(uuid.uuid4())
            rows.append({'parentUuid': tip, 'isSidechain': False, 'type': type_, 'uuid': id, 'timestamp': at(ix), 'sessionId': sid, 'cwd': cwd, 'version': '2.1.358', 'message': message})
            tip = id
    else:
        path = '%s/.codex/sessions/%s/rollout-%s-%s.jsonl' % (out, at(0)[:10].replace('-', '/'), at(0)[:19].replace(':', '-'), sid)
        row = lambda ix, type_, payload: rows.append({'timestamp': at(ix), 'type': type_, 'payload': payload})
        row(0, 'session_meta', {'session_id': sid, 'id': sid, 'timestamp': at(0), 'cwd': cwd, 'cli_version': '0.180.0', 'source': 'vscode'})
        done = lambda ix, item: row(ix, 'event_msg', {'type': 'item_completed', 'thread_id': sid, 'turn_id': 't', 'item': item})
        for ix, (kind, b, _) in enumerate(chat):
            if kind == 'user_message':
                row(ix, 'event_msg', {'type': 'task_started', 'turn_id': 't'})
                row(ix, 'response_item', {'type': 'message', 'id': 'msg_' + b['uuid'], 'role': 'user', 'content': [{'type': 'input_text', 'text': b['text']}]})
                done(ix, {'type': 'UserMessage', 'id': b['uuid'], 'content': [{'type': 'text', 'text': b['text']}]})
            elif kind == 'assistant_text':
                done(ix, {'type': 'AgentMessage', 'id': b['message_id'], 'content': [{'type': 'Text', 'text': b['text']}]})
                row(ix, 'response_item', {'type': 'message', 'id': b['message_id'], 'role': 'assistant', 'content': [{'type': 'output_text', 'text': b['text']}]})
            elif kind == 'tool_use':
                row(ix, 'response_item', {'type': 'function_call', 'id': 'fc_' + b['id'], 'name': 'exec_command', 'arguments': json.dumps({'cmd': b['input']['command']}), 'call_id': b['id']})
            elif kind == 'tool_result':
                row(ix, 'response_item', {'type': 'function_call_output', 'id': 'fco_' + b['tool_use_id'], 'call_id': b['tool_use_id'], 'output': 'Process exited with code 0\nOutput:\n' + b['content']})
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'w') as file:
        file.writelines(json.dumps(r, ensure_ascii=False) + '\n' for r in rows)
    return path


main()
