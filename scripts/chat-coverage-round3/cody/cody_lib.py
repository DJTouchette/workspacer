"""What the cody_*.py probes share: a rig with cody_model.py, and the chat and the
rollout in one form, [(U|A|R|C|O, text)], to be compared item by item."""
import glob, os, random, re, sys
COV = os.environ.get('COV_SCRIPTS', '/home/user/rev/cov/scripts/chat-coverage')
sys.path.insert(0, COV)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rig as rig_module
from rig import *
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
HEREC = os.path.dirname(os.path.abspath(__file__))


class CodyRig(Rig):
    def __init__(self, name, ids='unique', **k):
        self.ids = ids; super().__init__('cody-%s-%s' % (name, os.path.basename(rig_module.BIN)), **k)

    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HEREC + '/cody_model.py', str(self.model), self.log, self.ids]); time.sleep(0.3)
        return super().start(*a, **k)

    def anew(self):
        """Ends the engine, takes chats.db away, starts: an import from the file."""
        self.stop()
        for f in glob.glob(self.root + '/data/chats.db*'): os.remove(f)
        self.start()

    def thread(self, id):
        """The Codex thread of a session."""
        f = self.root + '/data/codex-threads/%s.json' % id
        for f in glob.glob(self.root + '/**/codex-threads/%s.json' % id, recursive=True): return json.load(open(f))
        return {}


def rollouts(rig, thread=None):
    out = sorted(glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True))
    return [f for f in out if not thread or thread in os.path.basename(f)]


def rows(path, upto=None):
    data = open(path, 'rb').read()
    return [json.loads(l) for l in data[:upto].splitlines() if l.strip()]


def mark(text):
    """A call or its output, by the first marker (m-...) in it."""
    m = re.search(r'm-[a-z0-9-]+', text if isinstance(text, str) else json.dumps(text))
    return m.group(0) if m else re.sub(r'\s+', ' ', text if isinstance(text, str) else json.dumps(text))[:70]


def of_file(rig, path, upto=None):
    """What a rollout says (with what it builds on), by the model's items; a user's message by its event."""
    out = []
    for r in rows(path, upto):
        p = r['payload']; k = p.get('type')
        if r['type'] == 'session_meta' and p.get('history_base') and not out:
            b = p['history_base']
            base = [f for f in rollouts(rig) if os.path.basename(f).endswith(b['thread_id'] + '.jsonl')]
            out += of_file(rig, base[0], b['end_byte_offset']) if base else [('!', 'base gone')]
        if r['type'] == 'event_msg' and k == 'user_message': out.append(('U', p['message'].strip()))
        if r['type'] == 'event_msg' and k == 'item_completed' and p['item'].get('type') == 'UserMessage': out.append(('U', ''.join(c.get('text', '') for c in p['item']['content']).strip()))
        if r['type'] == 'response_item':
            if k == 'message' and p['role'] == 'assistant': out.append(('A', ''.join(c['text'] for c in p['content'])))
            if k == 'reasoning': out.append(('R', '\n\n'.join(c['text'] for c in p['summary'])))
            if k in ('function_call', 'custom_tool_call'): out.append(('C', mark(p.get('arguments') or p.get('input') or '')))
            if k in ('function_call_output', 'custom_tool_call_output'): out.append(('O', mark(p['output'])))
    return out


def of_chat(rig, id, items=None):
    out = []
    for i in items if items is not None else whole(rig, id):
        k = i['kind']
        if k == 'user_message': out.append(('U', i['text'].strip()))
        elif k == 'assistant_text': out.append(('A', i['text']))
        elif k == 'reasoning': out.append(('R', i['text']))
        elif k == 'tool_use': out.append(('C', mark(i.get('input'))))
        elif k == 'tool_result': out.append(('O', mark(i.get('content'))))
        else: out.append((k, mark(json.dumps(i))))
    return out


def whole(rig, id):
    """All items, in pages."""
    s, r = rig.http('GET', '/sessions/%s/conversation' % id)
    if s != 200: return [{'kind': 'HTTP %s' % s, 'text': str(r)[:200]}]
    items = r['items']; return items


def diff(chat, want, outputs=False):
    """'' if the same; else where they part. Outputs are matched by mark unless the two say nothing alike."""
    import difflib
    f = lambda l: [(k, t if len(t) < 400 else t[:200] + '…%d…' % len(t) + t[-100:]) for k, t in l if outputs or k != 'O']
    a, b = f(chat), f(want)
    if a == b: return ''
    return '\n'.join('      ' + l[:260] for l in difflib.unified_diff([str(x) for x in b], [str(x) for x in a], 'file', 'chat', lineterm='', n=1))


bad = []
def check(what, why):
    """`why` is '' when all is well."""
    print('%-4s %s%s' % ('FAIL' if why else 'ok', what, '\n' + why if why else ''), flush=True)
    if why: bad.append(what)
    return not why


def told(items):
    """The chat's or file's own words without the instructions before the first message."""
    return [(k, re.sub(r'^.*?(?=Q\d+ )', '', t, flags=re.S) if k == 'U' else t) for k, t in items]


def compare(rig, id, path=None, live=True, want=None, items=None):
    """Is the chat what the rollout says? Calls that only the file has (marker m-fo-) may be missing (Codex
    never tells of them): returns (why, missing ones)."""
    if want is None: want = of_file(rig, path or rollouts(rig, rig.thread(id).get('thread'))[-1])
    want = told(want); raw = items if items is not None else whole(rig, id); chat = told(of_chat(rig, id, raw))
    a, b = [x for x in chat if x[0] not in ('O', 'decision')], [x for x in want if x[0] != 'O']
    # Codex drops the reply it is writing when a message comes, and its file never has that part (documented).
    # A cut answer still shows: its last piece does not end in a space.
    a[:] = [x for x in a if not (x[0] == 'A' and x not in b and x[1].endswith(' '))]
    # A message sent into a running turn stands where it was sent, in the file where Codex took it.
    sent = lambda l: sorted(x for x in l if re.match(r'Q\d+0[01] ', x[1]))
    if sent(a) != sent(b): more = '\n      steered: file %s, chat %s' % (sent(b), sent(a))
    else: more = ''
    for l in (a, b): l[:] = [x for x in l if x not in sent(l)]
    # Two that ran side by side stand in the order they ended (documented).
    for l in (a, b):
        for i in range(len(l) - 1):
            if l[i][1].endswith('-b') and l[i + 1] == ('C', l[i][1][:-1] + 'a'): l[i], l[i + 1] = l[i + 1], l[i]
    have = [x for x in a if x[0] == 'C']; gone = [x for x in b if x[0] == 'C' and 'm-fo-' in x[1] and x not in have]
    why = '' if a == [x for x in b if x not in gone] else diff(a, [x for x in b if x not in gone])
    why += more
    # A call's result is behind it and is its own.
    open_, pairs = {}, []
    for i in raw:
        if i['kind'] == 'tool_use': open_.setdefault(i['id'], []).append(mark(i['input']))
        if i['kind'] == 'tool_result':
            q = open_.get(i['tool_use_id']) or []
            m, got = (q.pop(0) if q else '(no call)'), mark(i.get('content'))
            if m != got and 'm-fo-' not in m: why += '\n      result %r stands for call %r' % (got, m)
    left = [m for q in open_.values() for m in q if 'm-fo-' not in m]
    return why, [m for _, m in gone], left
