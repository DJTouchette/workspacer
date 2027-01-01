#!/usr/bin/env python3
"""What the agents Juno starts report to her: their real last words, once, also
when the engine was killed while they worked or wrote, was away as they ended,
or when her own conversation is a new one.   pr3_reports.py [claude|codex ...]"""
from juno_common import *

rig = JunoRig('pr3-reports', config=config(summaryProvider='claude'))
check = Checks('reports')
LONG = ' '.join('word-%d' % i for i in range(40))


def say(text, mark):
    rig.say(juno.id, text + '\nSAY ' + mark); rig.has(juno.id, mark, 90); rig.settled(juno.id)


def spawned(provider, word, task):
    known = {r['sessionId'] for r in rig.bus('sessions.snapshots')}
    say('CALL spawn_agent ' + json.dumps({'cwd': rig.project, 'provider': provider, 'message': 'task-%s\n%s' % (word, task), 'label': 'child-' + word, 'skipPermissions': True}), 'spawned-' + word)
    new = [r['sessionId'] for r in rig.bus('sessions.snapshots') if r['sessionId'] not in known]
    if not new: raise RuntimeError('not started: %s' % rig.items(juno.id)[-3:])
    return new[0]


def told(id, word, wait=40):
    """Her messages that name that agent, after she started it."""
    def look():
        items = rig.items(juno.id); at = max((n for n, i in enumerate(items) if i['kind'] == 'assistant_text' and 'spawned-' + word in str(i.get('text'))), default=-1)
        return [i['text'] for i in items[at + 1:] if i['kind'] == 'user_message' and id in i['text']]
    return until(look, wait) or []


def reported(phase, id, word, *want):
    def run():
        got = told(id, word, 60); time.sleep(4); got = told(id, word, 1)
        text = '\n'.join(got); missing = [w for w in want if w not in text]
        return len(got) == 1 and not missing, '%d messages, without %s: %s; its chat ends %s' % (len(got), missing, text[-900:], rig.chat(id)[-2:]) if missing or len(got) != 1 else ''
    check(phase, 'she is told its last words, once', run); rig.settled(juno.id)


def main():
    global juno
    rig.start(); juno = Juno(rig); rig.settled(juno.id); time.sleep(8)
    for p in sys.argv[1:] or ['claude', 'codex']:
        w = 'plain-' + p; id = spawned(p, w, 'SLOW 1\nTOOL echo x\nSAY begins-%s %s ends-%s' % (w, LONG, w)); reported(p + ' running', id, w, 'begins-' + w, 'ends-' + w)
        rig.say(id, 'SLOW 4\nSAY user-made-me'); rig.has(id, 'user-made-me'); time.sleep(3)
        check.note(p + ' running', 'after a turn the user started', told(id, w)[1:])
        w = 'again-' + p; say('CALL send_message ' + json.dumps({'sessionId': id, 'text': 'SLOW 4\nSAY begins-' + w}), 'spawned-' + w); reported(p + ' running', id, w, 'begins-' + w)
        # Killed in the middle of the answer, up at once.
        w = 'cut-' + p; id = spawned(p, w, 'SLOW 12\nSAY begins-%s %s ends-%s' % (w, LONG, w)); time.sleep(5)
        rig.kill(); rig.start(); rig.settled(juno.id); reported(p + ' killed in the answer', id, w, 'begins-' + w, 'word-17', 'ends-' + w)
        # It ends while no engine runs.
        w = 'away-' + p; id = spawned(p, w, 'SLOW 8\nSAY begins-%s %s ends-%s' % (w, LONG, w)); time.sleep(3)
        rig.kill(); time.sleep(12); rig.start(); rig.settled(juno.id); reported(p + ' ended, engine away', id, w, 'begins-' + w, 'word-17', 'ends-' + w)
        # Her own conversation starts afresh while it works.
        w = 'fresh-' + p; id = spawned(p, w, 'SLOW 15\nSAY begins-%s ends-%s' % (w, w)); old = juno.id; juno.open(fresh=True); rig.settled(juno.id)
        check.note(p + ' fresh start', 'another session', juno.id != old); reported(p + ' fresh start', id, w, 'begins-' + w, 'ends-' + w)
        # Stopped by hand in the middle.
        w = 'stop-' + p; id = spawned(p, w, 'TOOL echo x\nSLOW 20\nSAY never-said'); time.sleep(5); rig.end(id); time.sleep(6)
        check.note(p + ' stopped by the user', 'told', told(id, w, 10))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
