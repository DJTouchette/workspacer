#!/usr/bin/env python3
"""What the web pages do to a chat: write to a stopped or paused session, hand
it off, change its model, show what a turn changed, delete it.
web_act.py <provider> [resume] [edits] [handoff] [delete]   (all without a part)"""
from web_lib import *

provider = sys.argv[1]; parts = sys.argv[2:] or ['edits', 'handoff', 'resume', 'delete']
rig = WebRig('web-act-' + provider); with_plugin(rig)
out = Results('act-' + provider + ('' if len(sys.argv) < 3 else '-' + '-'.join(parts)))
c = lambda phase, what, run: out.check(provider, phase, what, run)
N3 = '%s/notes.txt'
FILE, NEW = rig.project + '/notes.txt', rig.project + '/fresh.txt'
# Two lines for one, and a new file of two lines, each with the agent's own edit tool.
EDITS = {
    'claude': ['CALL Read ' + json.dumps({'file_path': FILE}), 'CALL Edit ' + json.dumps({'file_path': FILE, 'old_string': 'two', 'new_string': 'TWO\nTWO-B'}), 'CALL Write ' + json.dumps({'file_path': NEW, 'content': 'n1\nn2\n'})],
    'copilot': ['CALL edit ' + json.dumps({'path': FILE, 'old_str': 'two', 'new_str': 'TWO\nTWO-B'}), 'CALL create ' + json.dumps({'path': NEW, 'file_text': 'n1\nn2\n'})],
    'opencode': ['CALL read ' + json.dumps({'filePath': FILE}), 'CALL edit ' + json.dumps({'filePath': FILE, 'oldString': 'two', 'newString': 'TWO\nTWO-B'}), 'CALL edit ' + json.dumps({'filePath': NEW, 'oldString': '', 'newString': 'n1\nn2\n'})],
    'pi': ['CALL edit ' + json.dumps({'path': FILE, 'edits': [{'oldText': 'two', 'newText': 'TWO\nTWO-B'}]}), 'CALL write ' + json.dumps({'path': NEW, 'content': 'n1\nn2\n'})],
    'codex': ['CALL exec_command ' + json.dumps({'cmd': "apply_patch <<'EOF'\n*** Begin Patch\n*** Update File: notes.txt\n@@\n one\n-two\n+TWO\n+TWO-B\n three\n*** Add File: fresh.txt\n+n1\n+n2\n*** End Patch\nEOF"})],
}
EDITS['acp'] = EDITS['opencode']


def edits(b):
    open(FILE, 'w').write('one\ntwo\nthree\n')
    for a in (['add', '.'], ['commit', '-qm', 'notes']): subprocess.run(['git', *a], cwd=rig.project, check=True)
    pair = json.loads(rig.cli('--json', 'token', 'pair', '--scope', 'triage', '--drives-full-access').stdout)
    code = pair.get('code') or pair.get('pairingCode') or re.search(r'[A-Za-z0-9_-]{24}', json.dumps(pair)).group(0)
    id = rig.launch(provider, 'question-1-mango\n%s\nSAY answer-1-kiwi' % '\n'.join(EDITS[provider]))
    rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(3)
    c('running', 'the agent edited both files', lambda: (open(FILE).read() == 'one\nTWO\nTWO-B\nthree\n' and os.path.exists(NEW) and open(NEW).read() == 'n1\nn2\n', [str(i)[:300] for i in rig.items(id)]))
    print('     calls:', [(i['name'], sorted(i['input']) if isinstance(i['input'], dict) else i['input']) for i in rig.items(id) if i['kind'] == 'tool_use'], flush=True)
    b.open('tri', '/m-next/#pair=' + code); tri = Next.__new__(Next); Page.__init__(tri, b, 'tri'); tri.wait('return !!document.querySelector("[data-open]")', 20)
    def looks(phase):
        n = Next(b, 'e'); n.chat(id); n.shows('answer-1-kiwi', 20, '[data-tx]'); time.sleep(1.5)
        card = lambda p: p.text('.files').replace('\n', ' ')
        c(phase, 'next, full control: +4 -1 in 2 files', lambda: ('2 files' in card(n) and '+4' in card(n) and '−1' in card(n), card(n) or 'no card: ' + n.tx()))
        n.expand(); n.shot('%s-%s-next-edits' % (provider, phase))
        def diff():
            n.click('.files'); n.shows('fresh.txt', 10, '#overlay'); first = n.text('#overlay')
            n.eval("[...document.querySelectorAll('#overlay [data-i]')].find((x) => x.innerText.includes('notes.txt')).click()"); n.shows('TWO-B', 10, '#overlay')
            return holds(first + n.text('#overlay'), 'notes.txt', 'fresh.txt', 'TWO-B')
        c(phase, 'next: the turn\'s files and diff', diff); n.close()
        tri.hash('#/'); time.sleep(0.3); tri.chat(id); tri.shows('answer-1-kiwi', 20, '[data-tx]'); time.sleep(1.5)
        c(phase, 'next, triage phone: +4 -1 in 2 files', lambda: ('2 files' in card(tri) and '+4' in card(tri) and '−1' in card(tri), card(tri) or 'no card: ' + tri.tx()))
        tri.expand(); tri.shot('%s-%s-next-triage-edits' % (provider, phase))
        o = Old(b, 'eo'); o.chat(id); o.shows('answer-1-kiwi'); time.sleep(0.5); t = o.text().replace('\n', ' ')
        c(phase, 'm: 2 changed files with their lines', lambda: ('files · 2' in t.lower() and '+0 −0' not in t, t[-400:])); o.shot('%s-%s-old-edits' % (provider, phase)); o.close()
        p = plugin_page(b, name='ep', session=id); p.shows('answer-1-kiwi', 15, '#chat'); s = p.text('#stats').replace('\n', ' ')
        c(phase, 'timeline: 2 files touched', lambda: ('touched 2' in s, s)); c(phase, 'timeline: shows the change', lambda: holds(p.text('#fileView') + p.text('#fileList'), 'fresh.txt')); p.shot('%s-%s-timeline-edits' % (provider, phase)); p.close()
    looks('running'); rig.end(id); rig.restart(); looks('stopped+up'); tri.close()


def handoff(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    for phase in ('running', 'stopped'):
        if phase == 'stopped': rig.end(id); rig.restart()
        n = Next(b, 'h'); n.chat(id); n.shows('answer-1-kiwi', 20, '[data-tx]'); n.click('[data-island] .tt'); time.sleep(0.7); menu = n.text('#overlay'); n.shot('%s-%s-next-menu' % (provider, phase))
        c(phase, 'next menu: handoff and model', lambda: holds(menu, 'Continue with another agent', 'Model'))
        def model():
            n.click('#overlay [data-model-pick]'); n.wait("return !/Loading models/.test(document.querySelector('#overlay').innerText)", 25); time.sleep(0.5)
            t = n.text('#overlay') or n.text('#notice'); n.shot('%s-%s-next-model' % (provider, phase)); n.eval("document.querySelector('#overlay [data-scrim]')?.click()")
            return n.eval("return true") and len([l for l in t.split('\n') if l.strip()]) > 1, t
        c(phase, 'next: model list', model)
        def go(fresh):
            seen = len(rig.requests()); n.hash('#/s/' + id); time.sleep(0.5); n.eval("document.querySelector('#overlay [data-scrim], #overlay [data-x]')?.click()"); n.click('[data-island] .tt'); time.sleep(0.4)
            n.click('#overlay [data-%s]' % ('fresh' if fresh else 'handoff')); time.sleep(1.5); n.click('#overlay [data-brief=%s]' % ('summary' if fresh else 'mechanical')); time.sleep(0.3)
            n.shot('%s-%s-next-%s' % (provider, phase, 'fresh' if fresh else 'handoff')); sheet = n.text('#overlay')
            n.click('#overlay [data-go]')
            if not n.wait('return location.hash.startsWith("#/s/") && location.hash !== "#/s/" + arg', 90, id): return False, 'no new session: %s | %s | %s' % (n.text('#notice'), sheet[:200], n.text('#overlay')[-200:])
            new = n.eval('return location.hash.slice(4)'); n.wait('const i = document.querySelector("[data-input]"); return i && i.value', 10)
            draft = n.eval('return document.querySelector("[data-input]").value'); note = n.text('#notice')
            path = (re.search(r'brief at (\S+),', draft) or [0, ''])[1]
            brief = open(path).read() if path and os.path.exists(path) else ''; more = path[:-3] + '-transcript.md'
            if os.path.exists(more): brief += open(more).read()
            asked = json.dumps([r['turns'] for r in rig.requests(seen)])
            if fresh: return 'question-1-mango' in asked and bool(brief), 'model read the chat: %s; note %r; brief %r' % ('question-1-mango' in asked, note, brief[:300])
            return ('question-1-mango' in brief and 'answer-1-kiwi' in brief, 'note %r brief %r' % (note, brief[:300]))
        c(phase, 'next: Continue with another agent', lambda: go(False))
        if 'Start fresh' in menu: c(phase, 'next: Start fresh from a summary', lambda: go(True))
        else: print('-    %s %s: no Start fresh in the menu' % (provider, phase))
        n.close()


def power_cut():
    """The agents die with the engine."""
    rig.serve.kill(); rig.serve.wait(); rig.ws = None
    want = ('HOME=' + rig.home).encode(); keep = {str(rig.fake.pid)}
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if pid not in keep and want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): os.kill(int(pid), signal.SIGKILL)
        except (OSError, PermissionError): pass
    rig.start()


def resume(b):
    for s in rig.bus('sessions.snapshots', {}):   # /remote's only card is the one meant
        if s.get('mode') != 'stopped': rig.end(s['sessionId'], 10)
        rig.bus('sessionArchive.set', {'sessionId': s['sessionId'], 'archived': True})
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = 1
    for state in ('ended', 'power cut', 'app closed'):
        for page in ('next', 'm', 'remote'):
            if state == 'ended': rig.end(id); time.sleep(1)
            elif state == 'power cut': power_cut(); time.sleep(2)
            else: rig.restart(hard=False); time.sleep(2)
            mode = rig.row(id).get('mode')
            n += 1
            def run():
                if page == 'next': p = Next(b, 'r'); p.chat(id); time.sleep(1); send = lambda: p.send(ask(n)); toast = '#notice'
                elif page == 'm':
                    p = Old(b, 'r'); p.chat(id); time.sleep(1.5); toast = '#toast, .toast'
                    def send():
                        if p.eval("return document.querySelector('#send').disabled && document.querySelector('#msg').disabled"): raise RuntimeError('the box is off: ' + p.eval("return document.querySelector('#msg').placeholder"))
                        p.fill('#msg', ask(n)); p.click('#send')
                else:
                    p = Remote(b, 'r'); p.wait('return !!document.querySelector(".card")', 10); p.click('.card .cwd'); time.sleep(1); toast = '#toast, .toast'
                    # A one-line field.
                    def send(): p.fill('#chatInput', 'question-%d-mango SAY' % n); p.click('#chatSend')
                p.shot('%s-%s-%s-before' % (provider, state, page)); shown = p.text('[data-dock]').replace('\n', ' ')[:90] if page == 'next' else ''
                try:
                    send(); time.sleep(1.2); said = p.text(toast); p.shot('%s-%s-%s-sent' % (provider, state, page))
                    want = 'question-%d-mango' % n
                    ok = rig.has(id, want, 25, None)
                    left = p.eval("const e = document.querySelector('[data-input], #msg, #chatInput'); return e ? e.value : ''")
                    turns = [str(t) for k, t in rig.chat(id) if 'user' in k]
                    return ok and rig.settled(id) and sum(want in t for t in turns) == 1, 'was %s, shown %r; toast %r; left in the box %r; asked %s' % (mode, shown, said, left[:60], [t[:18] for t in turns])
                finally: p.close()
            print('     mode', mode, flush=True)
            if not c(state, page + ': a message resumes it', run) and rig.row(id).get('mode') == 'stopped':
                # Goes on for the next page's turn.
                try: rig.launch(provider, 'question-%d-again SAY' % n, resume=id); rig.has(id, 'question-%d-again' % n, 40, None); rig.settled(id)
                except Exception as e: print('     relaunch:', str(e)[:200])
    c('after all', 'the first turn is still there once', lambda: (sum('question-1-mango' in str(t) for k, t in rig.chat(id)) == 1, rig.chat(id)[:4]))


def delete(b):
    id = rig.launch(provider, ask(77)); rig.has(id, 'answer-77-kiwi'); rig.settled(id)
    n = Next(b, 'd'); n.hash('#/history'); n.wait('''return !!document.querySelector('[data-forget="' + arg + '"]')''', 15, id)
    c('running', 'next History: Delete is off', lambda: n.eval('''return document.querySelector('[data-forget="' + arg + '"]').disabled''', id))
    rig.end(id); n.wait('''return !document.querySelector('[data-forget="' + arg + '"]').disabled''', 10, id)
    off = '''return document.querySelector('[data-forget="' + arg + '"]').disabled'''
    said = lambda: n.eval('''return document.querySelector('[data-forget="' + arg + '"]').closest('.hrow').innerText''', id)
    # A finish nobody has looked at yet reads Finished, not Ended.
    c('stopped', 'next History: Delete comes on when it ends', lambda: (not n.eval(off, id), 'still off; mode %s, the row: %r' % (rig.row(id).get('mode'), said())))
    n.shot(provider + '-delete-next')
    if n.eval(off, id):
        n.chat(id); time.sleep(2); n.hash('#/history'); n.wait('''const e = document.querySelector('[data-forget="' + arg + '"]'); return e && !e.disabled''', 10, id)
        c('stopped', 'next History: Delete comes on once the chat was opened', lambda: (not n.eval(off, id), said()))
    n.click('[data-forget="%s"]' % id); time.sleep(2)
    c('stopped', 'next History: Delete takes it away', lambda: (not n.eval('''return !!document.querySelector('[data-forget="' + arg + '"]')''', id), n.text('#notice') + str(n.said())))
    n.shot(provider + '-deleted-next')
    c('stopped', 'the deleted chat is not read', lambda: (not rig.items(id), str(rig.items(id))[:200]))
    n.fill('input[type=search]', 'answer-77-kiwi'); n.shows('Not said in any message', 15)
    c('stopped', 'next: search no longer finds it', lambda: (not n.eval('return document.querySelectorAll("[data-hit]").length'), n.text()[-300:]))
    rig.restart(); c('stopped+up', 'still gone', lambda: (not rig.items(id) and id not in json.dumps(rig.bus('sessions.history', {})), str(rig.items(id))[:200])); n.close()


def main():
    rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}})
    b = Browser(rig)
    for part in parts:
        if part == 'edits' and provider not in EDITS: continue
        # A part on its own, so /remote's only card is the one meant.
        try: globals()[part](b)
        except Exception as e: out.check(provider, part, 'the part runs to its end', lambda: (False, repr(e)))
        for s in rig.bus('sessions.snapshots', {}):
            try: rig.end(s['sessionId'], 10); time.sleep(0.3); rig.bus('sessions.forget', {'sessionId': s['sessionId']})
            except Exception: pass
    out.save()


if __name__ == '__main__':
    try: main()
    finally: rig.close()
