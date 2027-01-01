#!/usr/bin/env python3
"""Who still shows what is in a provider's own file? Once a chat is saved, the
words in the provider's files (and in our copies of them) are changed to others
of the same length. Whatever then shows the changed words did not take them
from the saved chat. Also lists the provider files that the engine or the hub
opens for each read (fatrace).   pr3_marked.py <claude|codex> [transport]"""
import glob, re, sys, threading
from agents_lib import *
from agents_subagents import TASK

p = sys.argv[1]; transport = sys.argv[2] if len(sys.argv) > 2 else None
WORDS = {b'kiwi': b'KIWX', b'mango': b'MANGX', b'-ran': b'-RXN', b'plum': b'PLUX'}
OWN = ('.claude/projects', '.codex/sessions', '.codex/archived_sessions')
rig = AgentsRig('marked-%s-%s' % (p, transport or 'x'))
shown = {}


def mark():
    """Changes the words on disk, all but in the last line (the agent may be at it)."""
    n = 0
    for base in [rig.home + '/' + d for d in OWN] + [rig.root + '/data', '/tmp/claude-0', '/tmp/claude-%d' % os.getuid()]:
        if base.startswith('/tmp'): continue
        for path in glob.glob(base + '/**/*.jsonl', recursive=True):
            was = now = open(path, 'rb').read()
            for a, b in WORDS.items(): now = now.replace(a, b)
            if now != was:
                with open(path, 'r+b') as f: f.write(now)
                n += 1
    return n


class Opens:
    """Provider files that Workspacer itself opened."""
    def __init__(self):
        self.seen = []; self.p = subprocess.Popen(['fatrace', '-f', 'O'], stdout=subprocess.PIPE, text=True, cwd='/home')
        threading.Thread(target=self.read, daemon=True).start()
    def read(self):
        for line in self.p.stdout:
            m = re.match(r'(\S+?)\((\d+)\): \S+\s+(.*)', line)
            if m and m[1].startswith(('workspacer', 'tokio', 'hub', 'claudemon')) and rig.root in m[3] and (any(d in m[3] for d in OWN) or 'transcripts' in m[3] or '/.codex/' in m[3] or '/.claude' in m[3]): self.seen.append(m[3].replace(rig.home, '~').replace(rig.root, '.'))
    def take(self):
        time.sleep(0.25); got, self.seen = self.seen, []; return sorted(set(got))


def look(phase, what, run):
    opens.take()
    try: said = run()
    except Exception as e: said = 'ERROR %s' % str(e)[:160]
    text = said if isinstance(said, str) else json.dumps(said, ensure_ascii=False)
    files = opens.take()
    bad = sorted({w.decode() for w in WORDS.values() if w.decode() in text})
    good = any(w.decode() in text for w in WORDS)
    word = 'FILE' if bad else 'chat' if good else 'none'
    if bad:
        i = text.find(bad[0]); files.append('"...%s..."' % text[max(0, i - 120):i + 40].replace('\n', ' '))
    shown[(phase, what)] = word
    print('%-4s %-16s %-36s %s%s' % (word, phase, what, '' if good else text[:110].replace('\n', ' ') + ' ', ' ; '.join(files)[:700]), flush=True)


def all_reads(phase, id):
    L = lambda what, run: look(phase, what, run)
    e = lambda path: rig.http('GET', '/sessions/%s%s' % (id, path))[1]
    b = lambda m, **a: rig.bus(m, dict({'sessionId': id}, **a))
    for r in ('/conversation', '/transcript', '/find?q=kiwi', '/checkpoints', '/output', ''): L('GET /sessions/:id' + r, lambda: e(r))
    L('find the changed word', lambda: json.dumps([m for m in e('/find?q=KIWX')['matches']]))
    L('search the changed word', lambda: str(rig.http('GET', '/search?q=KIWX')[1]['results'] if 'results' in rig.http('GET', '/search?q=KIWX')[1] else rig.http('GET', '/search?q=KIWX')[1]).replace("'query': 'KIWX'", '').replace('"query": "KIWX"', ''))
    for r in ('/sessions', '/history', '/search?q=kiwi', '/usage/report'): L('GET ' + r, lambda: rig.http('GET', r)[1])
    L('POST handoff', lambda: rig.http('POST', '/sessions/%s/handoff' % id, {'no_persist': True})[1])
    for m in ('sessions.conversation', 'sessions.transcript', 'sessions.snapshot', 'sessions.checkpoints', 'sessions.references'): L(m, lambda: b(m))
    for m in ('sessions.snapshots', 'sessions.history', 'sessions.recent', 'sessions.outside'): L(m, lambda: rig.bus(m, {}))
    L('sessions.forDirectory', lambda: rig.bus('sessions.forDirectory', {'cwd': rig.project}))
    L('sessions.search', lambda: rig.bus('sessions.search', {'query': 'kiwi'}))
    L('sessions.find', lambda: b('sessions.find', query='kiwi'))
    for m in ('launch.handoffBrief', 'launch.handoffAgentBrief'):
        def brief():
            r = b(m); more = r['path'][:-3] + '-transcript.md'
            return json.dumps(r) + open(r['path']).read() + (open(more).read() if os.path.exists(more) else '')
        L(m, brief)
    for t, a in (('get_conversation', {}), ('get_transcript', {}), ('get_snapshot', {})): L('mcp ' + t, lambda: rig.mcp_call(t, dict({'sessionId': id}, **a))[1])
    L('mcp list_agents', lambda: rig.mcp_call('list_agents', {'includeEnded': True})[1])
    L('mcp list_resumable_sessions', lambda: rig.mcp_call('list_resumable_sessions', {'cwd': rig.project})[1])
    for m, a in (('lookout.briefing', {}), ('lookout.catchUp', {'sessionId': id}), ('workflows.request', {'sessionId': id, 'request': 'list'})): L(m, lambda: rig.bus(m, a))
    L('cli logs', lambda: rig.cli('logs', id).stdout)
    L('cli ps --all', lambda: rig.cli('ps', '--all').stdout)
    for s in (rig.row(id).get('subagents') or [])[:1]:
        L('subagent on the row', lambda: s)
        L('subagent chat', lambda: rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (id, s['id']))[1])


def main():
    rig.start(); more = {'transport': transport} if transport else {}
    id = rig.launch(p, 'question-1-mango\nTOOL echo $((1000+1))-ran\nSAY answer-1-kiwi', **more)
    assert rig.has(id, 'answer-1-kiwi'), rig.chat(id); rig.settled(id)
    tool, args = TASK[p]
    rig.say(id, 'question-2-mango\nCALL %s %s\nSAY answer-2-kiwi' % (tool, json.dumps(args('do plum-work\nTOOL echo plum-$((1000+9))\nSAY child-plum'))))
    assert rig.has(id, 'answer-2-kiwi', 90), rig.chat(id); rig.settled(id); time.sleep(3)
    print('changed %d files' % mark()); all_reads('running', id)
    rig.kill(); mark(); rig.start(); time.sleep(3); all_reads('running+restart', id)
    rig.end(id); time.sleep(2); mark(); all_reads('stopped', id)
    rig.kill(); mark(); rig.start(); time.sleep(13); all_reads('stopped+restart', id)
    print('from a file:', sorted({w for (_, w), v in shown.items() if v == 'FILE'}))


if __name__ == '__main__':
    opens = Opens()
    try: main()
    finally: opens.p.kill(); rig.close()
