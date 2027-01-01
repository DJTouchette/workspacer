"""What the hand-off scripts share: the rig with resumes that name their
session, checks that print one line each, and per provider what an edit, a
read and the agent's own files are."""
import glob, traceback
from rig import *

# rig.py's fields for the providers' own conversations, relative to HOME.
OWN = {'claude': ['.claude/projects'], 'codex': ['.codex/sessions', '.codex/archived_sessions', '.codex/state_5.sqlite*', '.codex/*.sqlite*'],
       'copilot': ['.copilot'], 'opencode': ['.local/share/opencode'], 'pi': ['.pi/agent/sessions'],
       'acp': ['.local/share/opencode'], 'antigravity': ['.agy-stand-in'], 'mine': ['.agy-stand-in']}
STAND_IN = ('antigravity', 'mine')
# Must match `TAKEOVER_LEAD` (crates/workspacer-kernel) and `successor_prompt` (apps/native/src/launch/handoff.rs).
LEAD = 'You are taking over an in-progress session from another AI coding agent.'


def takeover(path):
    return (LEAD + ' First read the handoff brief at %s, then continue the work from where it left off — '
            "don't start over or redo completed steps. Reply with a one-paragraph summary of the state and your next step." % path)


def edits(provider, path):
    """Prompt lines with which that provider's agent writes `path` with its own edit tool."""
    if provider == 'claude': return 'CALL Write ' + json.dumps({'file_path': path, 'content': 'edited\n'})
    if provider == 'codex': return 'CALL exec_command ' + json.dumps({'cmd': "apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: %s\n+edited\n*** End Patch\nEOF" % path})
    if provider == 'copilot': return 'CALL create ' + json.dumps({'path': path, 'file_text': 'edited\n'})
    if provider in ('opencode', 'acp'): return 'CALL write ' + json.dumps({'filePath': path, 'content': 'edited\n'})
    if provider == 'pi': return 'CALL write ' + json.dumps({'path': path, 'content': 'edited\n'})
    return 'EDIT ' + path


def reads_file(provider, path):
    if provider == 'claude': return 'CALL Read ' + json.dumps({'file_path': path})
    if provider == 'copilot': return 'CALL view ' + json.dumps({'path': path})
    if provider in ('opencode', 'acp'): return 'CALL read ' + json.dumps({'filePath': path})
    if provider == 'pi': return 'CALL read ' + json.dumps({'path': path})
    if provider == 'codex': return 'TOOL cat ' + path
    return 'READ ' + path


class Rig(Rig):
    """`mine` is handoff_agent.py as a custom ACP agent; Antigravity is the
    same file. After `start` the results of `check` land in <root>/checks.json."""
    def __init__(self, name, **more):
        self.checks, self.phase, self.who = [], '', name
        super().__init__(name, **more)

    def settle_in(self, config):
        agents = [{'id': 'oc', 'name': 'OpenCode over ACP', 'command': CLIS + '/opencode', 'args': ['acp']},
                  {'id': 'mine', 'name': 'Mine', 'command': HERE + '/handoff_agent.py', 'args': ['acp']}]
        super().settle_in(config or json.dumps({'acp': {'agents': agents}}) + '\n')
        shutil.copy(HERE + '/handoff_agent.py', self.root + '/bin/agy')

    def env(self):
        # Copilot masks the key's value wherever its output has it: with the
        # key `x`, `tool.execution_start` arrives as `tool.e******ecution_start`.
        return dict(super().env(), COPILOT_PROVIDER_API_KEY='sk-fake-0123456789')

    def start(self, *args, **more):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE + '/handoff_model.py', str(self.model), self.log])
        for again in (True, False):
            try: return super().start(*args, **more)
            except RuntimeError as e:
                # On a loaded machine `serve` gives up on its own backend.
                if not again or 'readiness timed out' not in str(e): raise
                self.tell('serve gave up starting, once more', str(e)[-60:])

    def launch(self, provider, message=None, resume=None, engine=None, **more):
        if provider == 'mine': provider, more = 'acp', dict(more, acpAgent='mine')
        if resume and not (engine if engine is not None else provider in ('pi', 'opencode')):
            more['resumeSessionId'] = resume; resume = None
        return super().launch(provider, message, resume, engine=engine, **more)

    def resume(self, provider, id):
        """Starts a stopped session again, at its prompt."""
        self.launch(provider, None, resume=id); end = time.time() + 40
        while time.time() < end and self.row(id).get('mode') != 'input': time.sleep(0.2)
        time.sleep(1)

    def check(self, what, run):
        start = time.time()
        try:
            said = run(); ok, why = said if isinstance(said, tuple) else (bool(said), said)
        except Exception as e: ok, why = False, '%s: %s @%s' % (type(e).__name__, e, traceback.extract_tb(e.__traceback__)[1:2])
        why = why if isinstance(why, str) else json.dumps(why, ensure_ascii=False, default=str)
        self.checks.append(dict(rig=self.who, phase=self.phase, what=what, ok=bool(ok), why=why[:2000], s=round(time.time() - start, 1)))
        print('%-4s %-12s %-12s %-46s %s' % ('ok' if ok else 'FAIL', self.who, self.phase, what, '' if ok else why[:500].replace('\n', ' / ')), flush=True)
        return bool(ok)

    def tell(self, what, value):
        """Something to look at, not a check."""
        value = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, default=str)
        print('  .. %-12s %-12s %-46s %s' % (self.who, self.phase, what, value[:1500]), flush=True)
        return value

    def tried(self, run):
        """The value, or the refusal as text."""
        try: return run()
        except Exception as e: return 'REFUSED %s: %s' % (type(e).__name__, e)

    def close(self):
        super().close()
        json.dump(self.checks, open(self.root + '/checks.json', 'w'), indent=1)
        bad = [c for c in self.checks if not c['ok']]
        print('%s: %d checks, %d failed' % (self.who, len(self.checks), len(bad)), flush=True)

    def brief(self, id, method='launch.handoffBrief', timeout=200):
        """(reply, the brief, the transcript beside it)"""
        r = self.bus(method, {'sessionId': id}, timeout=timeout)
        if not r.get('path'): return r, '', ''
        text = open(r['path']).read(); beside = r['path'][:-3] + '-transcript.md'
        return r, text, open(beside).read() if os.path.exists(beside) else ''

    def heard(self, since, *words):
        """Whether one request to a model since then had all of `words`."""
        for r in self.requests(since):
            text = json.dumps(r['turns'], ensure_ascii=False)
            if all(w in text for w in words): return True
        return False

    def told(self):
        try: return [json.loads(l) for l in open(self.home + '/.agy-stand-in/told.jsonl')]
        except OSError: return []

    def lose(self, provider):
        """Deletes the provider's own conversations."""
        for own in OWN[provider]:
            for p in glob.glob(self.home + '/' + own):
                shutil.rmtree(p, ignore_errors=True) if os.path.isdir(p) else os.remove(p)


def holds(text, *words):
    text = text if isinstance(text, str) else json.dumps(text, ensure_ascii=False)
    missing = [w for w in words if w not in text]
    return not missing, 'without %s: %s' % (missing, text[-700:])


def in_order(text, *words):
    text = text if isinstance(text, str) else json.dumps(text, ensure_ascii=False)
    at = [text.find(w) for w in words]
    return -1 not in at and at == sorted(at), dict(zip(words, at))
