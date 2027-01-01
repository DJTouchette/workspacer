#!/usr/bin/env python3
"""`S` in the terminal app resumes any stopped chat with the default Claude
profile. Over the hub:
 - Pi and OpenCode chats have no launch record: is their saved chat still there?
 - a model in that profile: does it go along to Codex and Copilot?
And Codex's "Undo from here": is the chat right after a restart?
  apps_wrong_resume.py"""
from apps_lib import *

rig = Rig('apps-wrong-resume')


def press_s(p, id):
    if not os.path.exists(BIN + '/wks-tui'):  # a build of main has none: ask what the app asks
        try: return str(rig.bus('launch.spawn', {'cwd': rig.row(id)['cwd'], 'profileId': 'default', 'transport': 'pty', 'resumeSessionId': id}))
        finally: time.sleep(5)
    tui = Tui(rig, 150, 40).start()
    try:
        tui.open(row(p)); tui.keys('Escape', 'S', pause=5); said = tui.screen().splitlines()[0].strip()
        tui.save('tui-S-' + p); return said
    finally: tui.close()


def main():
    up(rig); ids = {}
    for p in ('pi', 'opencode'):
        ids[p] = named(rig, p, 'SAY answer-1-kiwi'); rig.has(ids[p], 'answer-1-kiwi'); rig.settled(ids[p]); rig.end(ids[p]); time.sleep(1)
        before = len(rig.items(ids[p])); said = press_s(p, ids[p]); time.sleep(2); after = len(rig.items(ids[p]))
        print('  ', p, 'items before', before, 'after S', after, '| app says:', re.sub(r'\s+', ' ', said), '| row:', rig.row(ids[p]).get('mode'))
        check(p, 'stopped', 'chat still there after S in the tui', before and after == before, 'before %d, after %d' % (before, after))
    rig.kill(); up(rig)
    for p in ('pi', 'opencode'): check(p, 'stopped+up', 'chat still there after S in the tui', len(rig.items(ids[p])) == 2, rig.http('GET', '/sessions/%s/conversation' % ids[p]))
    import sqlite3
    db = os.path.exists(rig.root + '/data/chats.db') and sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True)
    if db: print('   chats.db holds:', db.execute('select provider,(select count(*) from items where chat=chats.rowid) from chats').fetchall())

    id = named(rig, 'codex', 'SAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    for n in (2, 3): rig.say(id, 'question-%d\nSAY answer-%d-kiwi' % (n, n)); rig.has(id, 'answer-%d-kiwi' % n); rig.settled(id)
    second = next(i for i in rig.items(id) if 'question-2' in str(i.get('text')))
    print('   revert:', rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': second.get('uuid')})); time.sleep(1)
    texts = lambda: [str(i.get('text')) for i in rig.items(id)]
    want = ['answer-1-kiwi']; got = lambda: [w for w in re.findall(r'answer-\d-kiwi', '\n'.join(t for t in texts() if 'SAY' not in t))]
    check('codex', 'running', 'undo from here: later turns are gone', got() == want, texts())
    rig.say(id, 'SAY answer-4-kiwi'); rig.has(id, 'answer-4-kiwi'); rig.settled(id); want = ['answer-1-kiwi', 'answer-4-kiwi']
    check('codex', 'running', 'undo from here, then a message', got() == want, texts())
    rig.kill(); up(rig); time.sleep(3)
    check('codex', 'killed+up', 'undo from here, then a message', got() == want, texts())
    rig.end(id); time.sleep(1)
    check('codex', 'stopped', 'undo from here, then a message', got() == want, texts())

    if not os.path.exists(BIN + '/wks-tui'): return done(rig, 'apps_wrong_resume')
    profiles = json.dumps({'profiles': [{'id': 'default', 'name': 'Default', 'isDefault': True, 'configDir': '', 'extraArgs': ['--model', 'sonnet'], 'mcpItemIds': [], 'weight': 0}]})
    os.makedirs(rig.home + '/.config/workspacer', exist_ok=True)
    for f in (rig.config + '/claude-profiles.json', rig.home + '/.config/workspacer/claude-profiles.json'): open(f, 'w').write(profiles)
    for p in ('codex', 'copilot'):
        ids[p] = named(rig, p, 'SAY answer-1-kiwi', name='profile-' + p); rig.has(ids[p], 'answer-1-kiwi'); rig.settled(ids[p]); rig.end(ids[p]); time.sleep(1)
        tui = Tui(rig, 150, 40).start()
        try: tui.open('profile-' + p); tui.keys('Escape', 'S', pause=5)
        finally: tui.close()
        model = json.load(open(rig.root + '/data/agent-launches.json'))[ids[p]]['metadata']['settings'].get('model')
        check(p, 'stopped', "S keeps the Claude profile's model out of it", model != 'sonnet', 'launched with model %r' % model)
    done(rig, 'apps_wrong_resume')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
