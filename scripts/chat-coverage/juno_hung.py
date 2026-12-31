#!/usr/bin/env python3
"""The engine killed while an agent's own process does not answer (paused here;
seen by itself with OpenCode, which is busy for over a minute while it first installs its packages):
does Workspacer come up, and is the session still there?   juno_hung.py [providers]"""
import signal
from juno_common import *

check = Checks('hung')


def pause(rig, provider):
    """Pauses the agent's processes of this rig, not the shim that holds them."""
    home, paused = ('HOME=' + rig.home).encode(), []
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            args = open('/proc/%s/cmdline' % pid, 'rb').read(); name = args.split(b'\0')[0]
            if home not in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') or b'shim' in name or b'workspacer' in name: continue
            if provider.encode() in args: os.kill(int(pid), signal.SIGSTOP); paused.append(int(pid))
        except OSError: pass
    return paused


for provider in sys.argv[1:] or ['opencode', 'pi', 'codex', 'copilot', 'claude']:
    rig = JunoRig('juno-hung-' + provider); paused = []
    try:
        rig.start(); id = rig.launch(provider, 'question-1-mango\nSAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(3)
        paused = pause(rig, provider); rig.kill(); began = time.time()
        def up():
            try: rig.start()
            except Exception as e: return False, 'after %.0f s: %s' % (time.time() - began, str(e).strip().splitlines()[-1])
            return True, '%.1f s, %s' % (time.time() - began, rig.row(id).get('mode'))
        if not check(provider, 'the engine starts beside a hung agent (%d paused)' % len(paused), up):
            check(provider, 'and the next start has the session at work', lambda: (rig.start(), (rig.row(id).get('mode') != 'stopped', '%s, %s' % (rig.row(id).get('mode'), rig.chat(id))))[1])
    finally:
        for pid in paused:
            try: os.kill(pid, signal.SIGCONT)
            except OSError: pass
        rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
check.done('/dev/null')
