"""What the history_*.py probes share: cody_lib's rig with hist_model.py, the chat in one plain form, and its comparison
with an import of the same rollouts into an empty chats.db (`judge`)."""
import os, sys
sys.path.insert(0, '/home/user/rev/cody')
import cody_lib
from cody_lib import *
OWN = os.path.dirname(os.path.abspath(__file__))
OLD = {'timestamp', 'seq', 'ts', 'at', 'time'}


class HistRig(CodyRig):
    def __init__(self, name, t, ids='unique', **k): self.t = t; super().__init__('h-%s-%s' % (name, t), ids, **k)

    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', OWN + '/hist_model.py', str(self.model), self.log, self.ids]); time.sleep(.3)
        return super().start(*a, **k)

    def first(self, message='Q1 a\nTOOL echo m-1\nSAY end-1', end='end-1', **k):
        id = self.launch('codex', message, transport=self.t, **k); self.has(id, end, 60); self.settled(id); time.sleep(.3); return id

    def turn(self, id, message, end, wait=60):
        self.say(id, message); ok = self.has(id, end, wait); self.settled(id)
        if not ok: check('the turn that ends with %s' % end, '      it did not: %s' % self.chat(id)[-3:])

    def resume(self, id): self.launch('codex', None, resume=id, transport=self.t); self.settled(id); time.sleep(1)

    def until(self, f, wait=30):
        end = time.time() + wait
        while time.time() < end:
            v = f()
            if v: return v
            time.sleep(.1)

    def switch(self, build):
        """The next engine is this build; agents and their shims live on."""
        rig_module.BIN = '/home/user/rev/bin/' + build

    def mid(self, id, start): return next((i.get('uuid') or i.get('message_id') for i in self.items(id) if (i.get('text') or '').startswith(start)), None)


def plain(items):
    out = []
    for i in items:
        k = i['kind']
        if k == 'tool_use': t = '%s %s' % (i.get('name'), mark(i.get('input')))
        elif k == 'tool_result': t = mark(i.get('content')) + (' ERROR' if i.get('is_error') else '')
        else: t = i['text'] if 'text' in i else json.dumps({a: b for a, b in i.items() if a not in OLD and not a.endswith(('id', 'uuid')) and a != 'kind'}, sort_keys=True)
        if i.get('questions'): t += ' ?%d' % len(i['questions'])
        out.append((k, re.sub(r'^.*?(?=Q\d+ )', '', t, flags=re.S).strip() if k == 'user_message' else t))
    return out


def show(l, n=60): return ' | '.join('%s:%s' % ({'user_message': 'U', 'assistant_text': 'A', 'tool_use': 'C', 'tool_result': 'O', 'reasoning': 'R'}.get(k, k), (t[:n] if len(t) <= n else t[:n // 2] + '…' + t[-n // 2:]).replace('\n', '\\')) for k, t in l)


def differ(got, want, a='want', b='got'):
    import difflib
    if got == want: return ''
    return '\n'.join('      ' + l[:230] for l in difflib.unified_diff([str(x) for x in want], [str(x) for x in got], a, b, lineterm='', n=1))


def judge(r, ids, what='', ignore=()):
    """All ended; each chat as saved against one imported anew; then the same after that engine starts again. `ignore`:
    kinds that only a live engine knows of."""
    for id in ids:
        if r.row(id).get('mode', 'stopped') != 'stopped': r.end(id)
    time.sleep(1); was = {id: plain(whole(r, id)) for id in ids}; r.stop(); r.start()
    for n, id in enumerate(ids): check('%s chat %d: after stop and start' % (what, n), differ(plain(whole(r, id)), was[id]))
    r.anew(); ok = True
    for n, id in enumerate(ids):
        new = plain(whole(r, id)); f = lambda l: [x for x in l if x[0] not in ignore and not (x[0] == 'assistant_text' and x[1].endswith(' ') and x not in new)]   # an answer that was cut off: a known limit
        gone = [x for x in new if 'm-fo-' in x[1] and x not in was[id]]
        if gone: print('     (known limit: only the file has %s)' % [x for _, x in gone][::2]); new = [x for x in new if x not in gone]
        ok &= check('%s chat %d: as an import' % (what, n), differ(f(was[id]), f(new), 'import', 'saved'))
    return was


def done(r):
    log = open(r.root + '/serve.log').read()
    for w in ('panicked', 'could not be brought up'):
        if w in log: check('serve.log', '      ' + next(l for l in log.splitlines() if w in l)[:300])
    print('%d bad' % len(bad), flush=True)
