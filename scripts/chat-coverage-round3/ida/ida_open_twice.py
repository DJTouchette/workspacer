#!/usr/bin/env python3
"""One Claude conversation open in a Workspacer session and in a terminal of the
user's own (`claude --resume <id>` by hand), which take turns. Everything said
in both is to be in the chat: running, stopped, after a restart, imported anew.
   ida_open_twice.py [pty|stream]"""
from ida_lib import *
import pty, select, threading
how = (sys.argv[1:] or ['pty'])[0]


class Hand:
    """A claude the user started, in a pty of its own."""
    def __init__(self, rig, *args):
        self.pid, self.fd = pty.fork()
        if not self.pid:
            os.chdir(rig.project); os.execvpe(CLIS + '/claude', ['claude', '--dangerously-skip-permissions', *args], dict(rig.env(), TERM='xterm-256color', COLUMNS='120', LINES='40'))
        self.seen = b''; threading.Thread(target=self.read, daemon=True).start()
    def read(self):
        try:
            while True: self.seen += os.read(self.fd, 65536)
        except OSError: pass
    def say(self, text): os.write(self.fd, text.encode()); time.sleep(0.4); os.write(self.fd, b'\r')
    def end(self):
        try: os.kill(self.pid, signal.SIGKILL); os.waitpid(self.pid, 0)
        except OSError: pass


def in_file(rig, word, wait=20):
    end = time.time() + wait
    while time.time() < end:
        for f in glob.glob(rig.projects() + '/*.jsonl'):
            if any('"assistant"' in l and word in l for l in open(f)): return os.path.basename(f)
        time.sleep(0.2)


def main():
    rig = IdaRig('ida-twice-' + how); hand = None
    try:
        rig.start(); id = rig.launch('claude', 'SAY ws-one', transport=how); rig.has(id, 'ws-one'); rig.settled(id)
        hand = Hand(rig, '--resume', id); time.sleep(5); said_ = ['ws-one']
        for n in range(1, 4):
            hand.say('SAY hand-%d' % n); print('hand', n, 'in', in_file(rig, 'hand-%d' % n)); said_.append('hand-%d' % n); time.sleep(1.5)
            rig.say(id, 'SAY ws-more-%d' % n); rig.has(id, 'ws-more-%d' % n); rig.settled(id); said_.append('ws-more-%d' % n); time.sleep(1)
        rows = [json.loads(l) for l in open(rig.file_of(id))]; num = {r['uuid']: i for i, r in enumerate(rows) if r.get('uuid')}
        for r in rows:
            if r.get('uuid') and r['type'] in ('user', 'assistant') and not r.get('isMeta'): print('    ', num[r['uuid']], '<-', num.get(r['parentUuid']), r['type'], str(text_of_row(r))[:30])
        def look(when):
            a = [str(t) for k, t in rig.chat(id) if k == 'assistant_text']; check(sorted(a) == sorted(said_), when, a)
        look('running'); hand.end(); rig.end(id); time.sleep(1); look('stopped'); rig.restart(hard=False); look('after a restart'); time.sleep(12); look('after the background import')
        rig.stop(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); look('imported anew')
    finally:
        if hand: hand.end()
        rig.close(); report('open twice ' + how)


main()
