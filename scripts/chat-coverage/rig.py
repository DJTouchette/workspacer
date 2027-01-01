"""An isolated Workspacer (hub + engine, the real `workspacer serve`) with the
real agent CLIs against fake_model.py. Nothing here uses an account or leaves
the machine.

    rig = Rig('name'); rig.start()
    s = rig.launch('codex', 'SAY hello')       # hub: launch.spawn, or the engine for pi/opencode
    rig.settled(s); rig.kill(); rig.start(); rig.chat(s)

COV_BIN   directory with the `workspacer-rust` binary under test
COV_CLIS  node_modules/.bin with claude, codex, copilot, opencode, pi
COV_SHIM  wks-shim
COV_NO_CLAUDE=1  the engine finds no claude at all
COV_STANDIN=1    copilot, opencode and pi are the repo's own stand-ins
          (services/claudemon/tests/support/agents.py in COV_TREE), an ACP agent is agy; no claude
"""
import json, os, shutil, signal, socket, subprocess, time, urllib.error, urllib.request, uuid
from websockets.sync.client import connect

HERE = os.path.dirname(os.path.abspath(__file__))
S = '/tmp/claude-0/s/925860408139/scratchpad'
TREE = os.environ.get('COV_TREE', '/home/user/ws225')
BIN = os.environ.get('COV_BIN', '/home/user/covbin/225')
CLIS = os.environ.get('COV_CLIS', S + '/cli/node_modules/.bin')
SHIM = os.environ.get('COV_SHIM')
STANDIN = bool(os.environ.get('COV_STANDIN'))
ROOTS = os.environ.get('COV_ROOTS', '/home/user/cov')
# Which providers' chats #225 saves; claude and codex read their files until PR 3.
PROVIDERS = ['claude', 'codex', 'copilot', 'opencode', 'pi', 'antigravity', 'acp']


def free():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


class Refused(Exception):
    pass


class Rig:
    def __init__(self, name, fresh=True, config=''):
        self.root = '%s/%s' % (ROOTS, name)
        if fresh: shutil.rmtree(self.root, ignore_errors=True)
        self.home, self.config, self.project = (self.root + d for d in ('/home', '/config', '/project'))
        for d in (self.home, self.config, self.project, self.root + '/data', self.root + '/bin'): os.makedirs(d, exist_ok=True)
        self.model, self.port, self.api, self.hook, self.mcp = free(), free(), free(), free(), free()
        self.log = self.root + '/model.jsonl'
        self.serve = self.fake = self.ws = None
        self.calls = 0
        self.token = 'cov-owner-token-0123456789abcdef0123456789abcdef'
        self.model_url = 'http://127.0.0.1:%d' % self.model
        if fresh: self.settle_in(config)

    def settle_in(self, config):
        sh = lambda *a: subprocess.run(a, cwd=self.project, check=True, capture_output=True, env=dict(os.environ, HOME=self.home))
        open(self.project + '/README.md', 'w').write('# project\n')
        sh('git', 'init', '-q', '-b', 'main'); sh('git', 'config', 'user.email', 't@example.com'); sh('git', 'config', 'user.name', 'T')
        sh('git', 'add', '.'); sh('git', 'commit', '-qm', 'first')
        def write(path, text):
            os.makedirs(os.path.dirname(path), exist_ok=True); open(path, 'w').write(text)
        v1 = self.model_url + '/v1'
        write(self.home + '/.claude.json', json.dumps({'hasCompletedOnboarding': True, 'bypassPermissionsModeAccepted': True, 'theme': 'dark', 'customApiKeyResponses': {'approved': ['sk-ant-fake'], 'rejected': []}, 'projects': {self.project: {'hasTrustDialogAccepted': True}}}))
        write(self.home + '/.claude/settings.json', json.dumps({'skipDangerousModePermissionPrompt': True, 'env': {'ANTHROPIC_BASE_URL': self.model_url, 'ANTHROPIC_API_KEY': 'sk-ant-fake'}}))
        write(self.home + '/.codex/config.toml', 'model = "gpt-5.4"\nmodel_provider = "fake"\ncheck_for_update_on_startup = false\n[model_providers.fake]\nname = "fake"\nbase_url = "%s"\nwire_api = "responses"\nrequires_openai_auth = false\n[projects."%s"]\ntrust_level = "trusted"\n' % (v1, self.project))
        write(self.home + '/.config/opencode/opencode.json', json.dumps({'autoupdate': False, 'share': 'disabled', 'model': 'fake/fake-model', 'small_model': 'fake/fake-model', 'provider': {'fake': {'npm': '@ai-sdk/openai-compatible', 'name': 'Fake', 'options': {'baseURL': v1, 'apiKey': 'x'}, 'models': {'fake-model': {'name': 'Fake', 'tool_call': True, 'limit': {'context': 200000, 'output': 8000}}}}}}))
        write(self.home + '/.pi/agent/models.json', json.dumps({'providers': {'fake': {'baseUrl': v1, 'apiKey': 'x', 'api': 'openai-completions', 'models': [{'id': 'fake-model', 'name': 'Fake', 'contextWindow': 200000, 'maxTokens': 8000}]}}}))
        write(self.home + '/.pi/agent/settings.json', json.dumps({'defaultProvider': 'fake', 'defaultModel': 'fake-model'}))
        shutil.copy(HERE + '/agy', self.root + '/bin/agy')
        if STANDIN:
            for cli in ('copilot', 'opencode', 'pi'): shutil.copy(TREE + '/services/claudemon/tests/support/agents.py', self.root + '/bin/' + cli); os.chmod(self.root + '/bin/' + cli, 0o755)
        # `opencode acp`: a real ACP agent, as a user's custom agent.
        acp = {'acp': {'agents': [{'id': 'oc', 'name': 'OpenCode over ACP', 'command': CLIS + '/opencode', 'args': ['acp']}]}}
        if STANDIN: acp['acp']['agents'][0].update(command=HERE + '/agy', args=['acp'])
        write(self.config + '/config.yaml', json.dumps(acp) + '\n' if not config else config)

    def env(self):
        clean = {k: v for k, v in os.environ.items() if not k.startswith(('CLAUDE', 'ANTHROPIC', 'WKS_', 'WORKSPACER', 'OPENAI', 'CODEX', 'COPILOT', 'GITHUB', 'GH_', 'XDG', 'MCP'))}
        if STANDIN or os.environ.get('COV_NO_CLAUDE'): clean['WKS_CLAUDE_BIN'] = '/nonexistent/claude'
        if STANDIN: clean.update({'WKS_%s_BIN' % c.upper(): self.root + '/bin/' + c for c in ('copilot', 'opencode', 'pi')})
        return dict(clean, HOME=self.home, PATH='%s/bin:%s:%s' % (self.root, CLIS, os.environ['PATH']), SHELL='/bin/bash',
                    WORKSPACER_SHIM_BIN=SHIM or BIN + '/wks-shim', WORKSPACER_USAGE_POLL_ON_BOOT='0', DISABLE_AUTOUPDATER='1', CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC='1',
                    ANTHROPIC_BASE_URL=self.model_url, ANTHROPIC_API_KEY='sk-ant-fake', IS_SANDBOX='1',
                    COPILOT_PROVIDER_BASE_URL=self.model_url + '/v1', COPILOT_PROVIDER_API_KEY='sk-fake-0123456789abcdef', COPILOT_MODEL='fake-model', COPILOT_OFFLINE='true',
                    OPENCODE_DISABLE_MODELS_FETCH='1', OPENCODE_DISABLE_AUTOUPDATE='1', OPENCODE_DISABLE_LSP_DOWNLOAD='1', PI_OFFLINE='1',
                    NO_PROXY='127.0.0.1,localhost', no_proxy='127.0.0.1,localhost')

    # Copilot blanks its key out of all it prints, so that is no short word.

    # -- the processes ------------------------------------------------------
    def start(self, args=(), wait=60):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE + '/fake_model.py', str(self.model), self.log])
        out = open(self.root + '/serve.log', 'a')
        self.serve = subprocess.Popen(self.command('serve', *args), stdout=out, stderr=out, env=self.env(), cwd=self.root, start_new_session=True)
        end = time.time() + wait
        while True:
            try:
                self.connect()
                self.http('GET', '/health'); self.bus('sessions.snapshots', {})
                return self
            except Exception as e:
                if self.serve.poll() is not None: raise RuntimeError('serve ended: ' + open(self.root + '/serve.log').read()[-2000:])
                if time.time() > end: raise RuntimeError('not up: %r' % e)
                time.sleep(0.2)

    def command(self, *args):
        """The `workspacer` CLI against this hub; `serve` is this too."""
        base = [BIN + '/workspacer-rust', '--config-dir', self.config, '--token', self.token, '--hub-port', str(self.port)]
        if args[0] == 'serve':
            args = ['serve', '--claudemon-api-port', str(self.api), '--claudemon-hook-port', str(self.hook), '--mcp-port', str(self.mcp),
                    '--claudemon-db-path', self.root + '/data/state.db', '--data-dir', self.root + '/data', '--home-dir', self.home, '--examples-dir', '', *args[1:]]
        return base + list(args)

    def cli(self, *args, timeout=60, **more):
        return subprocess.run(self.command(*args), env=self.env(), cwd=self.project, capture_output=True, text=True, timeout=timeout, **more)

    def kill(self):
        """kill -9: shims and their agents go on."""
        self.serve.kill(); self.serve.wait(); self.ws = None

    def stop(self, wait=30):
        self.serve.terminate(); self.serve.wait(wait); self.ws = None

    def restart(self, hard=True):
        self.kill() if hard else self.stop()
        return self.start()

    def close(self):
        """Ends everything this rig started, found by its own HOME."""
        for p in (self.serve, self.fake):
            if p and p.poll() is None: p.kill(); p.wait()
        want = ('HOME=' + self.home).encode()
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): os.kill(int(pid), signal.SIGKILL)
            except (OSError, PermissionError): pass

    # -- the bus, the engine, MCP ---------------------------------------------
    def connect(self, token=None):
        self.ws = connect('ws://127.0.0.1:%d/bus' % self.port, additional_headers={'Authorization': 'Bearer ' + (token or self.token)}, max_size=None, open_timeout=5, proxy=None)
        self.hello = json.loads(self.ws.recv(timeout=5))

    def bus(self, method, params=None, timeout=90):
        if self.ws is None: self.connect()
        self.calls += 1; id = 'c%d' % self.calls
        self.ws.send(json.dumps({'op': 'call', 'id': id, 'method': method, 'params': params or {}}))
        end = time.time() + timeout
        while True:
            f = json.loads(self.ws.recv(timeout=max(0.1, end - time.time())))
            if f.get('id') != id: continue
            if f['op'] == 'error': raise Refused('%s: %s' % (method, f.get('error')))
            return f.get('result')

    def http(self, verb, path, body=None, timeout=60, raw=False):
        """The engine's own API. (status, value)"""
        req = urllib.request.Request('http://127.0.0.1:%d%s' % (self.api, path), method=verb, data=None if body is None else json.dumps(body).encode(), headers={'Content-Type': 'application/json'})
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=timeout) as r: status, text = r.status, r.read().decode()
        except urllib.error.HTTPError as e: status, text = e.code, e.read().decode()
        try: return status, (text if raw else json.loads(text))
        except ValueError: return status, text

    def mcp_call(self, tool, args=None, token=None, headers=None):
        """One MCP tool as an outside client with `token` sees it: (is_error, text)."""
        url = 'http://127.0.0.1:%d/mcp' % self.mcp
        head = {'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream', 'Authorization': 'Bearer ' + (token or self.token), **(headers or {})}
        def post(msg, sid=None):
            req = urllib.request.Request(url, data=json.dumps(msg).encode(), headers=dict(head, **({'Mcp-Session-Id': sid} if sid else {})))
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=180) as r:
                sid = r.headers.get('Mcp-Session-Id') or sid; text = r.read().decode()
            for l in text.splitlines():
                l = l[5:].strip() if l.startswith('data:') else l
                if l.startswith('{') and '"id"' in l: return sid, json.loads(l)
            return sid, None
        sid, _ = post({'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'cov', 'version': '1'}}})
        post({'jsonrpc': '2.0', 'method': 'notifications/initialized'}, sid)
        if tool == 'tools/list': return post({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/list'}, sid)[1]
        r = post({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {'name': tool, 'arguments': args or {}}}, sid)[1]
        if 'error' in r: return True, json.dumps(r['error'])
        return bool(r['result'].get('isError')), '\n'.join(c.get('text', '') for c in r['result'].get('content', []))

    # -- sessions ---------------------------------------------------------------
    def launch(self, provider, message=None, resume=None, cwd=None, engine=None, **more):
        """Starts an agent; returns its session id. Through the hub, except Pi
        and OpenCode, which the hub refuses to start: those through the engine."""
        cwd = cwd or self.project
        if engine if engine is not None else provider in ('pi', 'opencode'):
            id = resume or str(uuid.uuid4())
            body = dict(provider=provider, cwd=cwd, session_id=id, first_message=message, bin='%s/%s' % (self.root + '/bin' if STANDIN else CLIS, provider), yolo=True)
            if provider == 'pi': body.update(transport='stream')
            if resume: body['resume'] = resume
            status, said = self.http('POST', '/sessions/spawn-managed', dict(body, **more))
            if status >= 300: raise Refused('spawn-managed %s: %s' % (provider, said))
            return id
        body = dict(provider=provider, cwd=cwd, skipPermissions=True)
        if message is not None: body['message'] = message
        if provider == 'acp': body['acpAgent'] = 'oc'
        if resume: body['resumeSessionId'] = resume
        return self.bus('launch.spawn', dict(body, **more))['sessionId']

    def say(self, id, text): return self.bus('sessions.sendMessage', {'sessionId': id, 'text': text})

    def row(self, id):
        status, row = self.http('GET', '/sessions/' + id)
        return row if status == 200 else {}

    def items(self, id):
        status, reply = self.http('GET', '/sessions/%s/conversation' % id)
        return reply['items'] if status == 200 else []

    def chat(self, id): return [(i['kind'], i.get('text') or i.get('content') or i.get('name')) for i in self.items(id)]

    def has(self, id, text, wait=60, kind='assistant'):
        """Waits until the agent said `text` (kind of item: see chat())."""
        end = time.time() + wait
        while time.time() < end:
            if any(text in str(t) and (kind is None or kind in k) for k, t in self.chat(id)): return True
            time.sleep(0.2)
        return False

    def settled(self, id, wait=60):
        """Waits until the agent is at its prompt again (or stopped)."""
        end = time.time() + wait
        while time.time() < end:
            if self.row(id).get('mode') in ('input', 'stopped', 'idle'): return True
            time.sleep(0.2)
        return False

    def end(self, id, wait=30):
        self.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGTERM'})
        end = time.time() + wait
        while time.time() < end:
            if self.row(id).get('mode', 'stopped') == 'stopped': return True
            time.sleep(0.2)
        return False

    def requests(self, since=0):
        """What reached the model, oldest first."""
        try: return [json.loads(l) for l in open(self.log)][since:]
        except OSError: return []
