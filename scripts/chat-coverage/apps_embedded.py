#!/usr/bin/env python3
"""The native app with its own backend: first launch imports an Electron
install's config, sessions and chats (made here by `workspacer serve`), then
chats go on in it, across `kill -9` of the app and across an OpenCode server
that does not answer.   apps_embedded.py [--hung] """
import sys, sqlite3
from apps_lib import *

who = ['claude', 'codex', 'copilot', 'pi', 'acp']
hung = '--hung' in sys.argv
rig = Rig('apps-embedded' + ('-hung' if hung else ''))


def whole(id, *words):
    said = '\n'.join(str(i.get('text') or i.get('content')) for i in rig.items(id) if i['kind'] in ('assistant_text', 'tool_result'))
    return all(said.count(w) == 1 for w in words), said


def attach(app, home, wait=90):
    """Points the rig at the hub inside the app."""
    def up():
        if app.proc.poll() is not None: raise RuntimeError('app ended: ' + open(app.data + '/app.log').read()[-1500:])
        try:
            ports = json.load(open(home + '/config/running-ports.json')); rig.port, rig.api = ports['hub'], ports['engineApi']
            rig.token = open(home + '/config/remote-token').read().strip(); rig.connect(); rig.http('GET', '/health'); return True
        except Exception: return False
    start = time.time(); ok = until(up, wait, 0.3); return ok and time.time() - start


def main():
    up(rig); ids = {}
    if not hung:
        for p in who: ids[p] = named(rig, p, 'question-1-mango\nTOOL echo $((1000+1))-ran\nSAY answer-1-kiwi'); rig.has(ids[p], 'answer-1-kiwi'); rig.settled(ids[p]); rig.end(ids[p])
    rig.stop(); fake = rig.fake
    app = Native(rig, name='own'); xdg = app.data
    os.makedirs(xdg + '/config', exist_ok=True); os.makedirs(xdg + '/data/claudemon', exist_ok=True)
    shutil.copytree(rig.config, xdg + '/config/workspacer')
    open(xdg + '/config/workspacer/remote-token', 'w').write(rig.token)  # the rig hands it over on the command line
    for f in os.listdir(rig.root + '/data'):
        if f.startswith(('state.db', 'chats.db')) and 'lock' not in f: shutil.copy(rig.root + '/data/' + f, xdg + '/data/claudemon/' + f)
    home = xdg + '/data/Workspacer Native'; args = ['--local', '--no-claude-hooks']  # HOME and XDG_* are the rig's own
    app.start(args=args, wait=60)
    try:
        took = attach(app, home); print('   app is up:', took, 's')
        check('all', 'embedded', 'native starts its own backend', bool(took), open(app.data + '/app.log').read()[-600:])
        if hung: return hang(app, home, args)
        chats = sqlite3.connect('file:%s/chats.db?mode=ro' % home, uri=True).execute('select provider,(select count(*) from items where chat=chats.rowid) from chats').fetchall()
        print('   imported chats.db:', chats)
        for p in who:
            ok, said = whole(ids[p], '1001-ran', 'answer-1-kiwi'); check(p, 'embedded', 'imported chat is whole', ok, said)
        app.row(row('copilot'), 20); s = app.text('embedded-copilot', app.CHAT); check('copilot', 'embedded', 'imported chat shows in the window', 'answer-1-kiwi' in s, s)
        # Not ACP: OpenCode keeps its sessions under XDG_DATA_HOME, which is another one in this app.
        for p in ('claude', 'codex', 'copilot'):
            try: rig.launch(p, resume=ids[p], cwd=rig.row(ids[p])['cwd']); time.sleep(3); rig.say(ids[p], 'question-2-mango\nTOOL echo $((1000+2))-ran\nSAY answer-2-kiwi'); why = ''
            except Refused as e: why = str(e)
            ok = rig.has(ids[p], 'answer-2-kiwi', 40); check(p, 'embedded', 'imported chat goes on', ok, why); rig.settled(ids[p])
        rig.ws = None; app.proc.kill(); app.proc.wait(); time.sleep(1); app.launch(args=args, wait=60)
        print('   again up:', attach(app, home))
        for p in ('claude', 'codex', 'copilot', 'acp', 'pi'):
            words = ['1001-ran', 'answer-1-kiwi'] + ([] if p in ('pi', 'acp') else ['1002-ran', 'answer-2-kiwi'])
            ok, said = whole(ids[p], *words); check(p, 'embedded, killed+up', 'chat whole, nothing twice', ok, said)
    finally:
        app.close(); rig.fake = fake; done(rig, 'apps_embedded')


def hang(app, home, args):
    ids = {p: named(rig, p, 'SAY answer-1-kiwi') for p in ('claude', 'opencode')}
    for p in ids: rig.has(ids[p], 'answer-1-kiwi'); rig.settled(ids[p])
    pids = [int(p) for p in os.listdir('/proc') if p.isdigit() and mine(p) and b'opencode\0serve' in cmd(p) and b'wks-shim' not in cmd(p)]
    print('   stopping', pids); [os.kill(p, signal.SIGSTOP) for p in pids]
    try:
        rig.ws = None; app.proc.kill(); app.proc.wait(); time.sleep(1); app.launch(args=args, wait=60)
        took = attach(app, home); app.shot('embedded-hung'); print('   up after', took)
        check('opencode', 'embedded, killed+up', 'app starts beside an OpenCode that hangs', bool(took), app.text())
        if took: check('claude', 'embedded, killed+up', 'Claude beside it lives on', rig.row(ids['claude']).get('mode') != 'stopped', rig.row(ids['claude']))
    finally:
        for p in pids:
            try: os.kill(p, signal.SIGCONT)
            except OSError: pass


def cmd(pid):
    try: return open('/proc/%s/cmdline' % pid, 'rb').read()
    except OSError: return b''


def mine(pid):
    try: return ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0')
    except OSError: return False


if __name__ == '__main__':
    try: main()
    finally: rig.close()
