#!/usr/bin/env python3
"""The `workspacer` CLI and `workspacer mcp` on a chat of one provider: with
its agent running, stopped, after an engine kill, and across a kill in the
middle of what they wait for.   agents_cli.py <provider> [start]"""
from agents_lib import *

provider = sys.argv[1]
rig, table = AgentsRig('agents-cli-' + provider), Table('agents_cli')
check = lambda phase, feature, run: table.check(feature, provider, phase, run)
STARTS = provider not in ('opencode', 'pi')     # the hub refuses to start those
AGENT = 'acp:oc' if provider == 'acp' else provider
# The same words each time, another answer each time: `tool said: <n>`.
COUNT = 'continue\nTOOL echo x >> {f}; echo $(wc -l < {f})-times\nSLOW 7'.format(f=rig.root + '/count')


def cli(*a, **k):
    p = rig.cli(*a, **k); return p.stdout + p.stderr + '\n[exit %d]' % p.returncode


def during(*args, kill_after=3, text=None, wait=60):
    """A command that waits, with the engine killed under it: what it printed."""
    if text: rig.say(id, text); time.sleep(1)
    p = subprocess.Popen(rig.command(*args), env=rig.env(), cwd=rig.project, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        time.sleep(kill_after); rig.kill(); time.sleep(1); rig.start()
        return p.communicate(timeout=wait)[0] + '\n[exit %d]' % p.returncode
    except subprocess.TimeoutExpired:
        p.kill(); return p.communicate()[0] + '\n[still waiting after %d s]' % wait
    finally: p.kill()


def reads(phase, last, *all):
    check(phase, 'logs --full', lambda: holds(cli('logs', id, '--full'), *all, *([] if len(all) < 7 else ['1004-ran'])))
    check(phase, 'logs --last', lambda: both(holds(cli('logs', id, '--last'), last), lacks(cli('logs', id, '--last'), all[0])))
    check(phase, 'logs -n 2', lambda: holds(cli('logs', id, '-n', '2'), last))
    check(phase, 'ps -a', lambda: holds(cli('ps', '-a'), id[:8]))
    o = Outside(rig)
    try:
        check(phase, 'mcp read', lambda: holds(o.call('read', id=id), last))
        check(phase, 'mcp read transcript', lambda: holds(o.call('read', id=id, transcript=True), *all))
        check(phase, 'mcp list all', lambda: holds(o.call('list', all=True), id[:8]))
        check(phase, 'mcp wait on an idle one: its last reply', lambda: holds(o.call('wait', id=id), last))
    finally: o.close()
    check(phase, 'wait on an idle one', lambda: holds(cli('wait', id), 'finished', '[exit 0]'))


def starts():
    def go():
        o = Outside(rig)
        try:
            one = o.call('start', prompt='SAY started-kiwi', agent=AGENT)
            two = o.call('start', prompt='SLOW 3\nSAY later-kiwi', agent=AGENT, wait=False)
            kid = re.search(r'with id (\w+)', two); return both(holds(one, 'started-kiwi'), holds(o.call('wait', id=kid.group(1)) if kid else two, 'later-kiwi'))
        finally: o.close()
    check('running', 'mcp start, wait', go)


def main():
    global id
    rig.start(); words = ['first-mango', '1000+1', 'answer-1-kiwi']
    ask = 'first-mango\nTOOL echo $((1000+1))-ran\nSAY answer-1-kiwi'
    if STARTS:
        said = cli('run', '--provider', AGENT, '--permission-mode', 'full-access', '--wait', ask, timeout=120)
        check('running', 'run --wait', lambda: holds(said, 'answer-1-kiwi', '[exit 0]'))
        id = next(r['sessionId'] for r in rig.bus('sessions.snapshots', {}) if r['provider'] == provider)
    else: id = rig.launch(provider, ask); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    check('running', 'send --wait', lambda: holds(cli('send', id, '--wait', 'second-mango\nSAY answer-2-kiwi', timeout=90), 'answer-2-kiwi', '[exit 0]'))
    words += ['second-mango', 'answer-2-kiwi']
    reads('running', 'answer-2-kiwi', *words)
    check('running', 'send --wait, same words twice', lambda: both(*(holds(cli('send', id, '--wait', COUNT, timeout=90), 'tool said: %d-times' % n) for n in (1, 2))))
    rig.settled(id)
    # The engine goes in the middle of a turn that is waited for.
    check('killed under it', 'send --wait, same words as before', lambda: holds(during('send', id, '--wait', COUNT), 'tool said: 3-times', '[exit 0]'))
    rig.has(id, '3-times', 30); rig.settled(id)
    check('killed under it', 'send --wait, new words', lambda: holds(during('send', id, '--wait', 'third-mango\nSLOW 7\nSAY answer-3-kiwi'), 'answer-3-kiwi', '[exit 0]'))
    rig.has(id, 'answer-3-kiwi', 30); rig.settled(id)
    check('killed under it', 'logs -f', lambda: holds(during('logs', id, '-f', text='fourth-mango\nTOOL echo $((1000+4))-ran\nSLOW 7\nSAY answer-4-kiwi', wait=30), 'fourth-mango', '1000+4', 'answer-4-kiwi'))
    rig.has(id, 'answer-4-kiwi', 30); rig.settled(id)
    def away():
        """Everything of the turn's end is said while no engine runs."""
        rig.say(id, 'fifth-mango\nSLOW 6\nSAY answer-5-kiwi'); time.sleep(1)
        p = subprocess.Popen(rig.command('logs', id, '-f'), env=rig.env(), cwd=rig.project, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        time.sleep(2); rig.kill(); time.sleep(8); rig.start(); time.sleep(12); p.kill()
        return holds(p.communicate()[0], 'fifth-mango', 'answer-5-kiwi')
    check('killed under it', 'logs -f, answered while no engine ran', away)
    check('killed under it', '  the chat has it', lambda: (rig.has(id, 'answer-5-kiwi', 20), rig.chat(id)[-3:]))
    rig.settled(id)
    def mcp_wait():
        o = Outside(rig)
        try:
            n = o.begin('send', id=id, message='sixth-mango\nSLOW 7\nSAY answer-6-kiwi'); time.sleep(3); rig.kill(); time.sleep(1); rig.start()
            return holds(o.end(n, 60), 'answer-6-kiwi')
        finally: o.close()
    check('killed under it', 'mcp send', mcp_wait)
    rig.has(id, 'answer-6-kiwi', 30); rig.settled(id)
    words += ['third-mango', 'answer-3-kiwi', 'fourth-mango', '1000+4', 'answer-4-kiwi', 'fifth-mango', 'answer-5-kiwi', 'sixth-mango', 'answer-6-kiwi']
    reads('restarted', 'answer-6-kiwi', *words)
    cli('stop', id); check('stopped', 'stop', lambda: (until(lambda: rig.row(id).get('mode') == 'stopped', 15), rig.row(id).get('mode')))
    reads('stopped', 'answer-6-kiwi', *words)
    rig.restart(); reads('stopped+up', 'answer-6-kiwi', *words)
    if STARTS:
        check('stopped+up', 'resume --wait with a message', lambda: holds(cli('resume', id, '--wait', 'seventh-mango\nSAY answer-7-kiwi', timeout=120), 'answer-7-kiwi', '[exit 0]'))
        check('resumed', '  the chat goes on', lambda: holds(cli('logs', id), *words, 'answer-7-kiwi'))
        check('resumed', '  the model was given what came before', lambda: holds(json.dumps(next(q['turns'] for q in reversed(rig.requests()) if q['answer'].get('text') == 'answer-7-kiwi')), 'answer-6-kiwi') if provider != 'antigravity' else True)
        cli('stop', id); time.sleep(1)
        check('stopped', 'resume without a message', lambda: holds(cli('resume', id, timeout=60), 'Resumed', '[exit 0]'))
        check('resumed', '  then send --wait', lambda: holds(cli('send', id, '--wait', 'eighth-mango\nSAY answer-8-kiwi', timeout=90), 'answer-8-kiwi'))
        starts()
    else: check('stopped+up', 'resume is refused with a reason', lambda: lacks(cli('resume', id, 'SAY x'), '[exit 0]'))
    table.save(rig)


if __name__ == '__main__':
    try:
        if sys.argv[2:] == ['start']: rig.start(); starts(); table.save(rig)
        else: main()
    finally: rig.close()
