#!/usr/bin/env python3
"""A chat begun in a terminal with plain `claude` or `codex`, continued in
Workspacer.   handoff_outside.py claude|codex"""
import fcntl, hashlib, pty, struct, sys, termios
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('handoff-outside-' + provider); rig.who = provider


def terminal(*argv, until, wait=60, send=()):
    """Runs the CLI in a terminal of its own until its model has answered."""
    pid, fd = pty.fork()
    if not pid:
        os.chdir(rig.project); os.execvpe(argv[0], argv, dict(rig.env(), TERM='xterm-256color'))
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 50, 160, 0, 0)); os.set_blocking(fd, False)
    seen, end, sent = b'', time.time() + wait, 0
    def read():
        nonlocal seen
        try:
            got = os.read(fd, 65536); seen += got
            if b'\x1b[6n' in got: os.write(fd, b'\x1b[1;1R')
            if b'\x1b[c' in got: os.write(fd, b'\x1b[?62;c')
        except (BlockingIOError, OSError): time.sleep(0.05)
    for step in [until, *send]:
        if step is not until: os.write(fd, step[0].encode()); time.sleep(0.4); read(); os.write(fd, b'\r')
        mark = step if step is until else step[1]
        while time.time() < end and not any(mark in json.dumps(r['turns']) for r in rig.requests()) : read()
        settle = time.time() + 3
        while time.time() < settle: read()
    for key in (b'\x03', b'\x03', b'\x04'): 
        try: os.write(fd, key)
        except OSError: pass
        t = time.time() + 0.6
        while time.time() < t: read()
    time.sleep(0.5)
    try: os.kill(pid, signal.SIGTERM)
    except OSError: pass
    os.waitpid(pid, 0); os.close(fd)
    return seen


def files(): return {p: hashlib.sha256(open(p, 'rb').read()).hexdigest() for root in OWN[provider][:1] for p in glob.glob(rig.home + '/' + root + '/**/*.jsonl', recursive=True)}
def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)
def said(id): return [w for k, t in rig.chat(id) for n in range(1, 10) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n) if k in ('user_message', 'assistant_text') and str(t).startswith(w)]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]


def reads(id, *ns):
    c = rig.check
    c('chat: old part and new, once', lambda: (said(id) == want(*ns), said(id)))
    c('chat: tool calls of the old part', lambda: (sum(i['kind'] == 'tool_use' for i in rig.items(id)) == len(ns), [i['kind'] for i in rig.items(id)]))
    c('search finds the old part', lambda: holds(rig.bus('sessions.search', {'query': 'said-1-kiwi'}), id))
    c('find in the chat', lambda: holds(rig.bus('sessions.find', {'sessionId': id, 'query': 'said-1-kiwi'}), 'said-1-kiwi'))
    c('hand-off has the old part', lambda: in_order(rig.brief(id)[2], *want(*ns)))
    c('mcp get_conversation', lambda: holds(rig.mcp_call('get_conversation', {'sessionId': id}), *want(*ns)))


def main():
    c = rig.check; model = rig.model
    rig.start(); rig.phase = 'terminal'
    conf = rig.home + '/.claude.json'; v = json.load(open(conf)); v['customApiKeyResponses'] = {'approved': ['sk-ant-fake'], 'rejected': []}; v['theme'] = 'dark'; json.dump(v, open(conf, 'w'))
    if provider == 'claude': screen = terminal('claude', '--dangerously-skip-permissions', '--model', 'sonnet', ask(1), until='tool-1-ran', send=[('ask-2-mango SAY', 'ask-2-mango')])
    else: screen = terminal('codex', '--yolo', ask(1), until='tool-1-ran', send=[('ask-2-mango SAY', 'ask-2-mango')])
    was = files(); rig.tell('its files', list(was))
    c('the terminal chat is there', lambda: (len(was) >= 1 and any('said-1-kiwi' in open(p).read() for p in was), screen[-1500:].decode('utf8', 'replace')))
    # A run without a person is left out.
    if provider == 'claude': subprocess.run(['claude', '-p', 'headless-mango'], env=rig.env(), cwd=rig.project, capture_output=True, timeout=60)
    else: subprocess.run(['codex', 'exec', 'headless-mango'], env=rig.env(), cwd=rig.project, capture_output=True, timeout=60, stdin=subprocess.DEVNULL)
    r = rig.tried(lambda: rig.bus('sessions.outside', {})); rig.tell('sessions.outside', r)
    c('outside: listed, by its first words', lambda: (len(r['conversations']) == 1 and 'ask-1-mango' in json.dumps(r), r))
    c('outside: query', lambda: ('ask-1' in json.dumps(rig.bus('sessions.outside', {'query': 'ask-1-mango'})) and 'ask-1' not in json.dumps(rig.bus('sessions.outside', {'query': 'nothing-like-it'})), ''))
    rig.tell('outside: not in search before it is continued', rig.bus('sessions.search', {'query': 'said-1-kiwi'}))
    old = r['conversations'][0]
    n = rig.tried(lambda: rig.bus('launch.continueOutside', {'provider': provider, 'id': old['id'], 'skipPermissions': True})); rig.tell('continued', n)
    id = n['sessionId']; rig.settled(id); time.sleep(1.5); rig.phase = 'continued'
    first = said(id); rig.tell('chat', rig.chat(id))
    c('nothing said yet: shows the old part', lambda: (first[:2] == want(1) and 'ask-2-mango' in first, first))
    rig.phase = 'killed, nothing said'; rig.restart(); rig.settled(id); c('shows the old part', lambda: (said(id) == first, said(id)))
    at = len(rig.requests()); rig.say(id, ask(3)); c('goes on', lambda: (rig.has(id, 'said-3-kiwi'), rig.chat(id)[-3:])); rig.settled(id)
    c('its agent remembers', lambda: rig.heard(at, 'said-1-kiwi', 'ask-3-mango'))
    c('the original is as it was', lambda: (all(files().get(p) == h for p, h in was.items()), ''))
    def reads_(): 
        c('chat: old part and new, once', lambda: (said(id) == first + want(3), said(id)))
        for what, run in (('search finds the old part', lambda: holds(rig.bus('sessions.search', {'query': 'said-1-kiwi'}), id)), ('find in the chat', lambda: holds(rig.bus('sessions.find', {'sessionId': id, 'query': 'said-1-kiwi'}), 'said-1-kiwi')),
                          ('hand-off has the old part', lambda: in_order(rig.brief(id)[2], *first, *want(3))), ('mcp get_conversation', lambda: holds(rig.mcp_call('get_conversation', {'sessionId': id}), *first, *want(3))),
                          ('history row', lambda: holds(rig.bus('sessions.history', {}), id)), ('not listed as outside any more', lambda: (rig.bus('sessions.outside', {})['conversations'] == [], rig.bus('sessions.outside', {})))): c(what, run)
    rig.phase = 'running'; reads_()
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); reads_()
    rig.end(id); time.sleep(1); rig.phase = 'stopped'; reads_()
    rig.phase = 'stopped+up'; rig.restart(); reads_()
    for p in was: os.remove(p)
    rig.phase = 'original gone'; rig.restart(); reads_()
    at = len(rig.requests()); rig.launch(provider, ask(4), resume=id); c('resumed without the original', lambda: (rig.has(id, 'said-4-kiwi'), rig.chat(id)[-3:])); rig.settled(id)
    c('chat whole', lambda: (said(id) == first + want(3, 4), said(id))); c('its agent remembers', lambda: rig.heard(at, 'said-1-kiwi', 'ask-4-mango'))
    rig.end(id); rig.kill(); rig.lose(provider); rig.phase = 'all files gone'; rig.start(); c('chat whole', lambda: (said(id) == first + want(3, 4), said(id)))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
