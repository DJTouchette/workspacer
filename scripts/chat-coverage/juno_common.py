"""What the juno_*.py scripts share: checks, Juno's own calls, and a look at
what a model was given to read. "Juno" is the assistant (the Lookout in code)."""
import re, sys
from rig import *


class Checks:
    """One line a check, and all of them in <rig>/<file>.json."""
    def __init__(self, name): self.name, self.rows = name, []

    def __call__(self, phase, what, run):
        start = time.time()
        try:
            said = run()
            ok, why = said if isinstance(said, tuple) else (bool(said), '' if said else 'false')
        except Exception as e: ok, why = False, '%s: %s' % (type(e).__name__, e)
        self.rows.append(dict(name=self.name, phase=phase, what=what, ok=bool(ok), why=str(why)[:1500], s=round(time.time() - start, 1)))
        print('%-4s %-12s %-15s %-44s %s' % ('ok' if ok else 'FAIL', self.name, phase, what, str(why)[:700].replace('\n', ' | ') if not ok or why else ''), flush=True)
        return bool(ok)

    def note(self, phase, what, value):
        print('info %-12s %-15s %-44s %s' % (self.name, phase, what, str(value)[:900].replace('\n', ' | ')), flush=True)

    def done(self, path):
        json.dump(self.rows, open(path, 'w'), indent=1)
        print('%s: %d checks, %d failed' % (self.name, len(self.rows), sum(not r['ok'] for r in self.rows)), flush=True)


def config(**lookout):
    """The rig's config.yaml with an `agents.lookout` section."""
    if os.environ.get('COV_JUNO'): lookout.setdefault('provider', os.environ['COV_JUNO'])  # Juno herself, where there is no claude
    acp = {'agents': [{'id': 'oc', 'name': 'OpenCode over ACP', 'command': CLIS + '/opencode', 'args': ['acp']}]}
    return json.dumps({'acp': acp, 'agents': {'lookout': lookout}}) + '\n'


def ask(n, *more):
    """Turn n. Its tool prints `ran-<1000+n>`, which nothing else says."""
    return '\n'.join(['question-%d-mango' % n, 'TOOL echo ran-$((1000+%d))' % n, *more, 'SAY answer-%d-kiwi' % n])


def edits(provider, new, old):
    """[(tool, prompt line)]: this CLI's own tools write the file `new` and change `old` (which says a)."""
    call = lambda tool, **args: (tool, 'CALL %s %s' % (tool, json.dumps(args)))
    patch = lambda text: ('apply_patch', call('exec_command', cmd="apply_patch <<'EOF'\n*** Begin Patch\n%s\n*** End Patch\nEOF" % text)[1])
    return {'claude': lambda: [call('Write', file_path=new, content='x\n'), call('Edit', file_path=old, old_string='a', new_string='b')],
            'codex': lambda: [patch('*** Add File: %s\n+x' % new), patch('*** Update File: %s\n@@\n-a\n+b' % old)],
            'copilot': lambda: [call('create', path=new, file_text='x\n'), call('edit', path=old, old_str='a', new_str='b')],
            'opencode': lambda: [call('write', filePath=new, content='x\n'), call('edit', filePath=old, oldString='a', newString='b')],
            'acp': lambda: [call('write', filePath=new, content='x\n'), call('edit', filePath=old, oldString='a', newString='b')],
            'pi': lambda: [call('write', path=new, content='x\n'), call('edit', path=old, edits=[{'oldText': 'a', 'newText': 'b'}])]}[provider]()


class Juno:
    """Juno's calls, made as its own session makes them over the bus."""
    def __init__(self, rig, **open): self.rig = rig; self.open(**open)

    def open(self, **params):
        self.opened = self.rig.bus('lookout.open', params, timeout=200)
        self.id = self.opened['sessionId']
        return self.opened

    def call(self, method, **params): return self.rig.bus('lookout.' + method, dict(params, callerSessionId=self.id), timeout=200)

    def ask(self, id, question): return self.call('askFork', sessionId=id, question=question)

    def catch_up(self, id): return self.call('catchUp', rootId=id)

    def briefing(self, **p): return self.call('briefing', **p)


def last_user(request): return next((t for r, t in reversed(request['turns']) if r == 'user'), '')


def whole(request): return '\n'.join(t for _, t in request['turns'])


def summaries(rig, since=0):
    """The prompts of lineage summaries that reached a model."""
    return [whole(r) for r in rig.requests(since) if 'Summarise this lineage' in whole(r)]


def long_reply(n): return 'SAY answer-%d-kiwi ' % n + ' '.join('word-%d' % i for i in range(30))


def new_requests(prompt):
    """The numbers of the questions a summary prompt gives as the user's requests, in order, with its heading."""
    m = re.search(r"The user's requests ([^\n]*?), oldest first[^\n]*:\n<<<\n(.*?)\n>>>", prompt, re.S)
    return (m.group(1), [int(n) for n in re.findall(r'question-(\d+)-mango', m.group(2))]) if m else (None, [])


def newest_reply(prompt):
    at = prompt.rfind('Final message:'); return re.findall(r'answer-(\d+)-kiwi', prompt[at:]) if at >= 0 else []


def until(run, wait=60, step=0.3):
    end = time.time() + wait
    while True:
        got = run()
        if got or time.time() > end: return got
        time.sleep(step)


class JunoRig(Rig):
    """A rig on juno_model.py. `agy`: another stand-in for Antigravity."""
    def __init__(self, name, agy=None, **more):
        super().__init__(name, **more)
        if agy: shutil.copy(HERE + '/' + agy, self.root + '/bin/agy')

    def start(self, *a, **b):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE + '/juno_model.py', str(self.model), self.log]); time.sleep(0.5)
        return super().start(*a, **b)
