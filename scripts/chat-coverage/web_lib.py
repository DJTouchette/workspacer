"""The hub's web pages in real Chromium, against a Rig: /m-next, /m, /remote
and the transcript-timeline plugin. Chromium is driven by web_driver.js (node's
`playwright`, which must be installed where `require` finds it).

COV_SHOTS  directory for screenshots
COV_OPENCODE_SEED  a ~/.config/opencode where OpenCode finished installing its
           plugin package. Without it OpenCode installs that some 25 s after its
           start and may answer nothing for up to two minutes meanwhile.
"""
import atexit, re, sys
from rig import *

SHOTS = os.environ.get('COV_SHOTS', S + '/res/web')
os.makedirs(SHOTS, exist_ok=True)
PHONE, DESK = {'width': 390, 'height': 844}, {'width': 1100, 'height': 800}


class WebRig(Rig):
    """Copilot blanks its provider key out of all it prints. The shared rig's
    key is `x`, which breaks every event with that letter in it (`tool.execution_start`,
    `exitCode`): no tool call and no end of a turn is seen."""
    def __init__(self, *args, **more):
        super().__init__(*args, **more)
        seed = os.environ.get('COV_OPENCODE_SEED', S + '/opencode-seed')
        if os.path.isdir(seed): shutil.copytree(seed, self.home + '/.config/opencode', dirs_exist_ok=True)
    def env(self): return dict(super().env(), COPILOT_PROVIDER_API_KEY='cov-provider-key-0123456789')


class Browser:
    def __init__(self, rig):
        self.rig, self.n = rig, 0
        self.p = subprocess.Popen(['node', HERE + '/web_driver.js'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        atexit.register(self.close)

    def js(self, body, **given):
        """Runs `body` in node; `given` are constants it sees."""
        self.n += 1
        head = ''.join('const %s = %s;\n' % (k, json.dumps(v)) for k, v in given.items())
        self.p.stdin.write(json.dumps({'id': self.n, 'js': head + body}) + '\n'); self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line: raise RuntimeError('the browser ended')
        r = json.loads(line)
        if 'error' in r: raise RuntimeError(r['error'][:1500])
        return r['value']

    def close(self):
        if self.p.poll() is None:
            self.p.stdin.close()
            try: self.p.wait(10)
            except Exception: self.p.kill()

    def open(self, name, path, size=PHONE, init=''):
        """A new tab `name` in a browser profile of its own."""
        self.js('''const c = await browser.newContext({viewport: size, deviceScaleFactor: 1, ...(epoch ? {serviceWorkers: 'block'} : {})});
          // COV_EPOCH: /m-next as if it read a chat anew when its epoch changes, to prove that this is the cause.
          if (epoch) await c.route(/app\\.bundle\\.js/, async (r) => { const a = await r.fetch(), was = 'if(u<n.seq)return', t = await a.text();
            if (!t.includes(was)) throw new Error('bundle changed'); p.said.push('epoch patched');
            await r.fulfill({response: a, body: t.replace(was, 'if(u<n.seq||(f&&f.epoch&&((n.e0=n.e1),(n.e1=f.epoch),n.e0&&n.e0!==n.e1)))return')}); });
          await c.grantPermissions(['clipboard-read', 'clipboard-write']).catch(() => {});
          if (init) await c.addInitScript(init);
          const p = await c.newPage(); kept[name] = p; p.said = [];
          p.on('pageerror', (e) => p.said.push('pageerror ' + e.message));
          p.on('console', (m) => { if (m.type() === 'error') p.said.push('console ' + m.text()); });
          p.on('dialog', (d) => { p.said.push('dialog ' + d.message()); d.accept(); });
          await p.goto(url, {waitUntil: 'load'});''', name=name, size=size, init=init, epoch=bool(os.environ.get('COV_EPOCH')), url='http://127.0.0.1:%d%s' % (self.rig.port, path))
        return Page(self, name)


class Page:
    def __init__(self, browser, name): self.b, self.name = browser, name

    def node(self, body, **given): return self.b.js('const page = kept[%s];\n%s' % (json.dumps(self.name), body), **given)
    def eval(self, body, arg=None): return self.node('return await page.evaluate(new Function("arg", %s), arg)' % json.dumps(body), arg=arg)
    def text(self, sel='body'): return self.eval('const e = document.querySelector(arg); return e ? e.innerText : ""', sel)
    def goto(self, path): return self.node("await page.goto(new URL(path, page.url()).href, {waitUntil: 'load'})", path=path)
    def hash(self, h): return self.eval('location.hash = arg', h)
    def reload(self): return self.node("await page.reload({waitUntil: 'load'})")
    def click(self, sel, timeout=5000): return self.node('await page.click(sel, {timeout})', sel=sel, timeout=timeout)
    def fill(self, sel, text): return self.node('await page.fill(sel, text)', sel=sel, text=text)
    def said(self): return self.node('return page.said')
    def close(self): return self.node('await page.context().close()')

    def shot(self, file):
        self.node('await page.screenshot({path})', path='%s/%s.png' % (SHOTS, file)); return file

    def wait(self, body, wait=20, arg=None):
        """Waits until the function body gives something true, in the page."""
        end = time.time() + wait
        while True:
            try: v = self.eval(body, arg)
            except RuntimeError as e: v = None; last = e
            if v or time.time() > end: return v
            time.sleep(0.15)

    def shows(self, text, wait=20, sel='body'):
        return bool(self.wait('const e = document.querySelector(arg[0]); return !!e && e.innerText.includes(arg[1])', wait, [sel, text]))


# -- /m-next ---------------------------------------------------------------------
OPEN_ALL = '''for (let n = 0; n < 6; n++) { const b = [...document.querySelectorAll(
  '.workline button[aria-expanded=false], .workrow[aria-expanded=false]')]; if (!b.length) break; b.forEach((x) => x.click()); }
  [...document.querySelectorAll('.toolrow')].filter((x) => !(x.nextElementSibling || {}).matches?.('pre.tout')).forEach((x) => x.click());'''


class Next(Page):
    """/m-next as a phone paired with the owner's token."""
    def __init__(self, browser, name='next', **more):
        browser.open(name, '/m-next/#token=' + browser.rig.token, **more)
        super().__init__(browser, name)
        assert self.wait('return !!document.querySelector(".screen") && !document.querySelector("[data-token]")', 20), self.text()

    def chat(self, id, wait=20):
        self.hash('#/s/' + id)
        return bool(self.wait('const t = document.querySelector("[data-tx]"); return !!t && !!t.children.length', wait))

    def expand(self): self.eval(OPEN_ALL); time.sleep(0.2)
    def tx(self): return self.text('[data-tx]')

    def send(self, text):
        self.fill('[data-input]', text)
        self.click('[data-send]')

    def notices(self): return self.text('#notices') or self.text('.notices')

    def pull_older(self, times=200):
        """Scrolls up until nothing older comes; the number of blocks."""
        return self.node('''let still = 0, n = 0;
          for (let i = 0; i < times && still < 8; i++) {
            const was = n;
            n = await page.evaluate(() => { const s = document.querySelector('[data-scroll]'); s.scrollTop = 0; s.dispatchEvent(new Event('scroll')); return document.querySelector('[data-tx]').children.length; });
            still = n === was && !(await page.$('.earlier')) ? still + 1 : 0;
            await sleep(120);
          }
          return n''', times=times)


class Old(Page):
    """/m, the older phone page."""
    def __init__(self, browser, name='old', **more):
        browser.open(name, '/m#token=' + browser.rig.token, **more)
        super().__init__(browser, name); time.sleep(0.5)

    def chat(self, id):
        self.goto('/m?agent=' + id)
        return self.shows('', 1)


class Remote(Page):
    """/remote, the page for a computer's browser."""
    def __init__(self, browser, name='remote', **more):
        browser.open(name, '/remote#token=' + browser.rig.token, size=DESK, **more)
        super().__init__(browser, name); time.sleep(1)


class Results:
    def __init__(self, name): self.name, self.rows = name, []

    def check(self, provider, phase, what, run):
        start = time.time()
        try:
            said = run()
            ok, why = said if isinstance(said, tuple) else (bool(said), '' if said else 'false')
        except Exception as e: ok, why = False, '%s: %s' % (type(e).__name__, e)
        self.rows.append(dict(provider=provider, phase=phase, what=what, ok=bool(ok), why=str(why)[:1500], s=round(time.time() - start, 1)))
        print('%-4s %-11s %-14s %-40s %s' % ('ok' if ok else 'FAIL', provider, phase, what, '' if ok else str(why)[:500].replace('\n', ' / ')), flush=True)
        return bool(ok)

    def save(self):
        json.dump(self.rows, open('%s/%s.json' % (SHOTS, self.name), 'w'), indent=1)
        print('%s: %d checks, %d failed' % (self.name, len(self.rows), sum(not r['ok'] for r in self.rows)))


def holds(text, *words):
    missing = [w for w in words if w not in text]
    return not missing, 'without %s: %s' % (missing, text[-600:])


def once(text, *words):
    n = {w: text.count(w) for w in words}
    return set(n.values()) == {1}, n


# -- what every page test says and looks for -----------------------------------------
def ask(n, tool=True, more=''):
    """A turn whose tool output is not in the question, so it is only seen when
    the tool's result is."""
    return 'question-%d-mango\n%s%sTHINK thought-%d-plum\nSAY answer-%d-kiwi' % (n, 'TOOL echo $((40+%d))-lime\n' % n if tool else '', more, n, n)


def whole(text, turns, each=True):
    """The text of a chat has turns 1..n, once each and in order, the answers
    besides the SAY line of their question."""
    words = [w for n in range(1, turns + 1) for w in ('question-%d-mango' % n, 'answer-%d-kiwi' % n)]
    ok, why = holds(text, *words)
    if not ok: return ok, why
    n = {w: text.count(w) for w in words}
    want = {w: 1 if w.startswith('q') else 2 for w in words}
    at = [text.find('question-%d-mango' % n) for n in range(1, turns + 1)]
    if each and n != want: return False, 'counts %s' % {k: v for k, v in n.items() if v != want[k]}
    return at == sorted(at), 'order %s' % at


def plugin_page(browser, id='workspacer.transcript-timeline', name='plugin', session=''):
    rig = browser.rig
    token = rig.bus('plugins.paneToken', {'id': id})
    token = token.get('token') if isinstance(token, dict) else token
    browser.open(name, '/plugins/ui/%s/?busToken=%s&cwd=%s&sessionId=%s' % (id, token, rig.project, session), size=DESK)
    return Page(browser, name)


def with_plugin(rig):
    """Puts the bundled Timeline example where the hub looks for plugins."""
    shutil.copytree(TREE + '/plugins/examples/transcript-timeline', rig.config + '/plugins/workspacer.transcript-timeline')
