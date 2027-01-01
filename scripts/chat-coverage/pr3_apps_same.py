#!/usr/bin/env python3
"""One chat with every kind of item, as the terminal app shows it while it is
new, after `kill -9`, stopped, read anew from the provider's file (chats.db
removed), and with the provider's files gone: what differs? With the Changes
pane and the Runs overlay each time.   pr3_apps_same.py <claude|codex> [pty]"""
import difflib, glob, sys
from apps_lib import *

p = sys.argv[1]; pty = 'pty' in sys.argv
rig = Rig('%s-%s%s' % (os.path.basename(sys.argv[0])[:-3], p, '-pty' if pty else ''))  # pr3_native_rich.py has the same chat
folder = rig.project + '/' + row(p); f = folder + '/changed-file.txt'
PATCH = "*** Begin Patch\n*** Update File: changed-file.txt\n@@\n-alpha\n+beta\n+gamma\n*** End Patch"
INNER = 'inner-question-lemon\nTOOL echo $((70+7))-date\nSAY inner-answer-pear'
EDIT = {'claude': ['CALL Read ' + json.dumps({'file_path': f}), 'CALL Edit ' + json.dumps({'file_path': f, 'old_string': 'alpha', 'new_string': 'beta\ngamma'})],
        'codex': ['CALL exec_command ' + json.dumps({'cmd': "apply_patch <<'EOF'\n%s\nEOF" % PATCH})]}[p]
SUB = {'claude': 'CALL Agent ' + json.dumps({'description': 'look-around', 'prompt': INNER, 'subagent_type': 'general-purpose', 'run_in_background': False}),
       'codex': 'OWN\nCALL spawn_agent ' + json.dumps({'message': INNER})}[p]
PLAN = {'claude': 'TodoWrite {"todos":[{"content":"step-olive","status":"pending","activeForm":"x"}]}', 'codex': 'update_plan {"plan":[{"step":"step-olive","status":"pending"}]}'}[p]
seen = {}


def turn(id, text, answer=None):
    rig.say(id, text); (rig.has(id, answer, 60) if answer else time.sleep(2)); rig.settled(id); time.sleep(0.4)


def flat(s):
    """Without what may differ: the clock, spinners, trailing space."""
    out = [re.sub(r'\b\d+(\.\d+)?(ms|s|m|h)\b( ago)?|\d\d:\d\d(:\d\d)?', '#', l).strip(' │┃▌') for l in trim(s).splitlines()[3:-2]]
    return [l for l in out if l]


def look(id, phase):
    items = rig.items(id); seen.setdefault('items', {})[phase] = [{k: v for k, v in i.items() if k not in ('timestamp', 'seq', 'at', 'id', 'source', 'started_at', 'ended_at')} for i in items]
    tui = Tui(rig, 150, 200, name='p' + phase.replace(' ', '')).start()
    try:
        tui.open(row(p)) if row(p) in tui.screen() else (tui.keys('Space', 'x', pause=1), tui.open(row(p)))
        tui.wait('answer-9-kiwi'); time.sleep(0.5); s = tui.screen(); tui.save('pr3-same-%s-%s' % (p, phase)); now = flat(s)
        tui.keys('Space', 'd', pause=1); d = tui.screen(); tui.save('pr3-changes-%s-%s' % (p, phase)); tui.keys('Escape')
        check(p, phase, 'tui changes pane has the edit', any('changed-file.txt' in l and re.search(r'\+2\s+[−-]1', l) for l in d.splitlines()), trim(d)[-600:])
        tui.open(row(p)); tui.keys('W', pause=2); w = tui.screen(); tui.save('pr3-runs-%s-%s' % (p, phase))
        over = trim(w); check(p, phase, 'tui runs overlay has the subagent', 'subagents' in over and 'no ' + 'subagents' not in over, over[-900:]); print('      runs:', [l for l in over.splitlines() if '✓' in l or '◐' in l][:4])
    finally: tui.close()
    first = next(iter(seen['items'])); seen.setdefault(first, now)
    def diff(a, b): return '\n'.join(l for l in difflib.unified_diff(a, b, lineterm='', n=0) if l[:3] not in ('---', '+++') and l[:2] != '@@')
    d = diff(seen[first], now); check(p, phase, 'tui shows what it showed at first', not d, d)
    a, b = ([json.dumps(i, sort_keys=True) for i in seen['items'][x]] for x in (first, phase)); d = diff(a, b); check(p, phase, 'engine has the same items', not d, d)
    kids = rig.row(id).get('subagents') or []
    print('      kids:', [(k.get('status'), k.get('description'), k.get('tokens')) for k in kids])
    for k in kids[:1]:
        try: said = json.dumps(rig.bus('sessions.subagentConversation', {'sessionId': id, 'agentId': k['id']}))
        except Refused as e: said = str(e)
        check(p, phase, "the subagent's chat", '77-date' in said and 'inner-answer-pear' in said, said[:600])


def build(*more):
    """The chat; its id. `more`: turns before the subagent, after which Codex has its own tools only."""
    from rig import HERE
    rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log])  # Codex's own spawn_agent, not Workspacer's
    os.makedirs(folder); open(f, 'w').write('alpha\n'); up(rig)
    id = named(rig, p, 'question-1-mango\nTOOL echo $((1000+1))-ran\nSAY answer-1-kiwi', **({'transport': 'pty'} if pty else {})); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    turn(id, 'question-2-mango\nTOOL echo oops-fig >&2; exit 3\nSAY answer-2-kiwi', 'answer-2-kiwi')
    turn(id, 'question-3-mango\nTHINK reasoned-olive\nSAY answer-3-kiwi', 'answer-3-kiwi')
    turn(id, 'question-4-mango\n%s\nSAY answer-4-kiwi' % '\n'.join(EDIT), 'answer-4-kiwi')
    for text, answer in more: turn(id, text, answer)
    turn(id, 'question-5-mango\n%s\nSAY answer-5-kiwi' % SUB, 'answer-5-kiwi'); time.sleep(4)
    try: print('compact:', rig.bus('sessions.compact', {'sessionId': id}))
    except Refused as e: print(e)
    time.sleep(5); rig.settled(id)
    turn(id, 'question-6-mango\nCALL %s\nSAY answer-6-kiwi' % PLAN, 'answer-6-kiwi')
    rig.say(id, 'question-7-mango\nSLOW 30\nSAY ' + ' '.join('zz%02d' % i for i in range(40))); time.sleep(5); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); rig.settled(id, 20); time.sleep(2)
    turn(id, 'question-9-mango\nSAY answer-9-kiwi', 'answer-9-kiwi')
    return id


def lose(*folders):
    """Moves files of the install away; the engine is down."""
    kept = rig.root + '/kept'; os.makedirs(kept, exist_ok=True)
    for d in folders:
        for x in glob.glob(d): shutil.move(x, '%s/%d-%s' % (kept, len(os.listdir(kept)), os.path.basename(x)))


OURS, THEIRS = (rig.root + '/data/chats.db*',), (rig.home + '/.claude/projects', rig.home + '/.codex/sessions')


def main():
    id = build()
    look(id, 'running'); rig.restart(); rig.settled(id); time.sleep(2); look(id, 'killed+up')
    rig.end(id); time.sleep(1.5); look(id, 'stopped'); rig.restart(); time.sleep(1); look(id, 'stopped+up')
    rig.stop(); lose(*OURS); up(rig); time.sleep(1); look(id, 'imported')
    rig.stop(); lose(*THEIRS); up(rig); time.sleep(1); look(id, 'files gone')
    json.dump(seen['items'], open(rig.root + '/items.json', 'w'), indent=1)
    done(rig, 'pr3_apps_same')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
