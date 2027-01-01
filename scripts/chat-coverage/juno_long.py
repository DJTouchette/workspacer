#!/usr/bin/env python3
"""Juno and a chat longer than what the engine keeps in memory (5000 items) and
than what one question reads (50 pages of 200).   juno_long.py antigravity|claude|codex
Antigravity (stand-in) really runs that many tools. For Claude and Codex the
CLI's own file is lengthened with copies of its first turn while no engine runs."""
import copy, glob
from juno_common import *

provider = sys.argv[1]
rig = JunoRig('juno-long-' + provider, config=config(summaryProvider='claude'))
check = Checks('long-' + provider)


def look(phase, id, last, whole_chat=True, task=True):
    def ask_it():
        since = len(rig.requests()); r = juno.ask(id, 'Why so-long?'); p = [whole(q) for q in rig.requests(since) if 'so-long' in whole(q)][0]
        first, end = 'question-1-mango' in p, 'question-%d-mango' % last in p and 'answer-%d-kiwi' % last in p
        info = 'transcript %s, first turn there: %s, last: %s, says it is incomplete: %s, %d characters' % (r['transcript'], first, end, 'INCOMPLETE' in p, len(p))
        return end and (first and not r['transcript']['olderUnread'] if whole_chat else 'INCOMPLETE' in p), info
    check(phase, 'a question, chat of %d items' % rig.http('GET', '/sessions/%s/conversation?limit=1' % id)[1]['seq'], ask_it)


def antigravity():
    n = 0
    def turn(tools, id=None):
        nonlocal n; n += 1; text = '\n'.join(['question-%d-mango' % n] + ['TOOL :'] * tools + ['SAY answer-%d-kiwi' % n])
        id = id or None
        if id: rig.say(id, text)
        else: id = rig.launch(provider, text)
        until(lambda: 'answer-%d-kiwi' % n in json.dumps(rig.http('GET', '/sessions/%s/conversation?limit=3' % id)[1]['items']), 120, 1); rig.settled(id); return id
    id = turn(450)
    for _ in range(6): turn(450, id)  # 6300 items
    look('running', id, n)
    def rebuilt():
        since = len(rig.requests()); juno.catch_up(id); p = summaries(rig, since)[-1]
        return 'Original task: <<<question-1-mango' in p and 'answer-%d-kiwi' % n in p, p[p.find('The user'):][:700]
    check('running', 'first catch-up knows the original task', rebuilt)
    time.sleep(3); rig.kill(); rig.start(); rig.settled(id); time.sleep(1); look('restarted', id, n)
    for _ in range(5): turn(450, id)  # 10800 items: over 50 pages
    look('restarted', id, n, False)
    def missed():
        since = len(rig.requests()); juno.catch_up(id); p = summaries(rig, since)[-1]
        return 'entries were not read' in p and 'answer-%d-kiwi' % n in p, p[p.find("The user's requests"):][:900]
    check('restarted', 'a catch-up with too much since says so', missed)
    rig.end(id); time.sleep(2); look('stopped', id, n, False)
    rig.kill(); rig.start(); time.sleep(1); look('stopped+up', id, n, False)


def lengthened(path, turns):
    """The file with its first turn copied `turns` - 1 times, as the CLI would have written them."""
    rows = [json.loads(l) for l in open(path)]
    says = lambda r: json.dumps(r)
    start = next(i for i, r in enumerate(rows) if 'question-1-mango' in says(r) and (r.get('type') in ('user',) or r.get('payload', {}).get('role') == 'user' or r.get('payload', {}).get('type') in ('user_message', 'task_started')))
    if provider == 'codex': start = max((i for i, r in enumerate(rows[:start]) if r.get('payload', {}).get('type') == 'task_started'), default=start)
    turn, out, parent = rows[start:], list(rows), next((r['uuid'] for r in reversed(rows) if r.get('uuid')), None)
    for n in range(2, turns + 1):
        new, ids = [], {}
        for r in turn:
            text = json.dumps(r).replace('question-1-mango', 'question-%d-mango' % n).replace('answer-1-kiwi', 'answer-%d-kiwi' % n)
            for old in set(re.findall(r'msg_\d{8}|toolu_\d{8}|call_\d{8}|fc_\d{8}', text)): text = text.replace(old, '%s-%d' % (old, n))
            if r.get('payload', {}).get('turn_id'): text = text.replace(r['payload']['turn_id'], str(uuid.uuid5(uuid.NAMESPACE_OID, '%s%d' % (r['payload']['turn_id'], n))))
            # Codex names a message by the id Workspacer sent it with: another turn has another.
            own = r.get('payload', {}).get('item', {})
            for old in [own.get(k) for k in ('client_id', 'id') if own.get('type') == 'UserMessage' and own.get(k)]: text = text.replace(old, str(uuid.uuid5(uuid.NAMESPACE_OID, '%s%d' % (old, n))))
            r = json.loads(text)
            if r.get('uuid'): r['uuid'], r['parentUuid'] = str(uuid.uuid4()), parent; parent = r['uuid']
            new.append(r)
        out += new
    open(path, 'w').write(''.join(json.dumps(r) + '\n' for r in out))


def from_file():
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); time.sleep(1); rig.end(id); time.sleep(2)
    items = len(rig.items(id)); rig.kill()
    path = [p for p in glob.glob(rig.home + ('/.claude/projects/*/*.jsonl' if provider == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True) if 'question-1-mango' in open(p).read()][0]
    turns = 1500; lengthened(path, turns)
    rig.start(); time.sleep(1); check.note('stopped+up', 'the file', '%s: %d turns, %d bytes, %d items a turn' % (path, turns, os.path.getsize(path), items))
    look('stopped+up', id, turns)


def main():
    global juno
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    antigravity() if provider == 'antigravity' else from_file()


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
