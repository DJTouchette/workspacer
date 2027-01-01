#!/usr/bin/env python3
"""The native app's own backend takes over the install of an older build
(COV_OLD), whose Claude and Codex chats are in the providers' files only: read,
searched, found, continued and written to in the window, also where the
provider has deleted its file since.   pr3_embedded_old.py"""
import rig as rigs, sqlite3
import apps_embedded as own
from apps_lib import *

rig = own.rig; NEW = rigs.BIN
SUB = {'claude': 'CALL Agent ' + json.dumps({'description': 'look-around', 'prompt': 'inner-question-lemon\nSAY inner-answer-pear', 'subagent_type': 'general-purpose', 'run_in_background': False}),
       'codex': 'OWN\nCALL spawn_agent ' + json.dumps({'message': 'inner-question-lemon\nSAY inner-answer-pear'})}
WHO = ('claude', 'codex')


def main():
    rig.fake = subprocess.Popen(['python3', rigs.HERE + '/agents_model.py', str(rig.model), rig.log])
    rigs.BIN = os.environ['COV_OLD']; up(rig); ids, lost = {}, {}
    for p in WHO:
        for which, name in ((ids, row(p)), (lost, 'lost-' + p)):
            which[p] = named(rig, p, 'question-1-mango\nTOOL echo oops-fig >&2; exit 3\nSAY answer-1-kiwi', name=name); rig.has(which[p], 'answer-1-kiwi'); rig.settled(which[p])
            rig.say(which[p], 'question-2-mango\n%s\nSAY answer-2-kiwi' % SUB[p]); rig.has(which[p], 'answer-2-kiwi'); rig.settled(which[p]); time.sleep(3); rig.end(which[p])
    time.sleep(12); rig.stop(); rigs.BIN = NEW; fake = rig.fake
    for p in WHO:  # the providers lose the files of these
        for d, _, files in os.walk(rig.home):
            for f in files:
                if lost[p] in f and f.endswith('.jsonl') and '/.workspacer/' not in d and 'claudemon' not in d: os.remove(d + '/' + f); print('   gone:', d.replace(rig.home, '~') + '/' + f)
    for f in glob_codex(lost['codex']): os.remove(f); print('   gone:', f.replace(rig.home, '~'))
    app = Native(rig, name='own'); xdg = app.data
    os.makedirs(xdg + '/config', exist_ok=True); os.makedirs(xdg + '/data/claudemon', exist_ok=True)
    shutil.copytree(rig.config, xdg + '/config/workspacer'); open(xdg + '/config/workspacer/remote-token', 'w').write(rig.token)
    for f in os.listdir(rig.root + '/data'):
        print('   old data:', f)
        if 'lock' in f: continue
        src = rig.root + '/data/' + f; (shutil.copytree if os.path.isdir(src) else shutil.copy)(src, xdg + '/data/claudemon/' + f)
    home = xdg + '/data/Workspacer Native'; args = ['--local', '--no-claude-hooks']
    app.start(args=args, wait=60)
    try:
        check('all', 'embedded', 'native starts its own backend', own.attach(app, home) is not False, open(app.data + '/app.log').read()[-600:])
        app.keys('ctrl+k'); app.type('oops-fig', 3); s = app.text('pr3-old-search'); check('all', 'just up', 'search sees chats not imported yet', s.count('oops') >= 3, s); app.keys('Escape')
        app.keys('Escape', 'g h', pause=1.5); print('   history at first:', [l for l in app.text('pr3-old-history-0', app.CHAT).splitlines() if re.search('saved|transcript|again|Saving|left', l)], rig.bus('sessions.chatImport', {}))
        until(lambda: not rig.bus('sessions.chatImport', {}).get('waiting') and not rig.bus('sessions.chatImport', {}).get('running'), 60, 1); time.sleep(4)
        print('   history then:', [l for l in app.text('pr3-old-history-1', app.CHAT).splitlines() if re.search('saved|transcript|again|Saving|left', l)], rig.bus('sessions.chatImport', {}))
        for p in WHO:
            for what, which, name in (('file there', ids, row(p)), ('file gone', lost, 'lost-' + p)):
                app.keys('Escape', 'Escape', 'g h', pause=1); app.keys('ctrl+a', 'BackSpace'); app.type(name, 1.5); app.keys('Return', pause=2); s = app.text('pr3-old-%s-%s' % (p, what.replace(' ', '-')), app.CHAT); flat = s.replace(' ', '')
                print('     items:', len(rig.items(which[p])), 'kids', [(k['id'], k['status']) for k in rig.row(which[p]).get('subagents') or []])
                check(p, 'imported', 'native shows the old chat (%s)' % what, all(w in flat for w in ('answer-1-kiwi', 'answer-2-kiwi')), s)
        for p in WHO:
            app.keys('Escape', 'Escape', 'g h', pause=1); app.keys('ctrl+a', 'BackSpace'); app.type(row(p), 1.5); app.keys('Return', pause=1.5, *[]); app.keys('Escape', 'i'); app.type('SAY Kiwi four'); app.keys('ctrl+Return', pause=2)
            check(p, 'imported', 'a message in the window continues it', rig.has(ids[p], 'Kiwi four', 40) and any('question-1-mango' in json.dumps(r) and 'Kiwi four' in json.dumps(r) for r in rig.requests()), app.text('pr3-old-go-on-' + p, app.CHAT)); rig.settled(ids[p])
            ok, said = own.whole(ids[p], 'answer-1-kiwi', 'answer-2-kiwi', 'Kiwi four'); check(p, 'continued', 'chat whole, nothing twice', ok, said)
        rig.ws = None; app.proc.kill(); app.proc.wait(); time.sleep(1); app.launch(args=args, wait=60); own.attach(app, home); time.sleep(3)
        for p in WHO:
            ok, said = own.whole(ids[p], 'answer-1-kiwi', 'answer-2-kiwi', 'Kiwi four'); check(p, 'killed+up', 'chat whole, nothing twice', ok, said)
            for k in rig.row(ids[p]).get('subagents') or []:
                try: said = json.dumps(rig.bus('sessions.subagentConversation', {'sessionId': ids[p], 'agentId': k['id']}))
                except Refused as e: said = str(e)
                check(p, 'killed+up', "the old subagent's chat", 'inner-answer-pear' in said, said)
    finally: app.close(); rig.fake = fake; done(rig, 'pr3_embedded_old')


def glob_codex(id):
    import glob
    names = [n for n in glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True) if 'lost-codex' in open(n).read(4000)]
    return names


if __name__ == '__main__':
    try: main()
    finally: rig.close()
