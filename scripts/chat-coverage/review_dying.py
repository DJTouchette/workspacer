#!/usr/bin/env python3
"""Messages sent every 20 ms while an agent dies or is ended: each one that was
answered "ok" is in the chat.   review_dying.py <provider> [kill|end|linger]"""
from review_lib import *

provider, how = sys.argv[1], (sys.argv + ['kill'])[2] if len(sys.argv) > 2 else 'kill'
rig = ReviewRig('review-dying-%s-%s' % (provider, how))
if how == 'linger':   # an ACP agent that closes its output and lives on for a while
    agy = rig.root + '/bin/agy'; s = open(agy).read()
    s = s.replace("    elif m == 'session/prompt':", "    elif m == 'session/prompt' and 'die-now' in line:\n        os.close(1); __import__('time').sleep(1.5); sys.exit()\n    elif m == 'session/prompt':"); open(agy, 'w').write(s)
rig.start()
try:
    lost_all = []
    for round_ in range(4):
        id = rig.launch(provider, 'SAY ready-word'); rig.has(id, 'ready-word', 100); rig.settled(id)
        took, stop = [], threading.Event()
        def send():
            n = 0
            while not stop.is_set():
                word = 'msg-%d-%03d' % (round_, n); n += 1
                status, said = rig.http('POST', '/sessions/%s/message' % id, {'text': 'SAY ' + word})
                if status < 300: took.append(word)
                time.sleep(0.02)
        if how == 'linger': rig.http('POST', '/sessions/%s/message' % id, {'text': 'die-now'})
        t = threading.Thread(target=send); t.start(); time.sleep(0.3)
        if how == 'kill':
            for p in rig.pids('agy' if provider == 'antigravity' else provider):
                c = open('/proc/%d/cmdline' % p).read()
                if 'wks-shim' not in c and 'workspacer' not in c.split('\0')[0]:
                    try: os.kill(p, signal.SIGKILL)
                    except OSError: pass
        if how == 'end': rig.end(id)
        time.sleep(3.5); stop.set(); t.join(); time.sleep(1); chat = [str(x) for k, x in rig.chat(id) if k == 'user_message']
        lost = [w for w in took if not any(w in x for x in chat)]; twice = [w for w in took if sum(w in x for x in chat) > 1]
        print('  round %d: %d taken, mode %s, lost %s, twice %s, end %s' % (round_, len(took), rig.row(id).get('mode'), lost[:12], twice[:5], [str(x)[:90] for k, x in rig.chat(id)][-1:])); lost_all += lost + twice
        if rig.row(id).get('mode') != 'stopped': rig.end(id)
    check('%s %s: every message that was taken is in the chat once' % (provider, how), not lost_all, '%d are not' % len(lost_all))
finally: rig.close()
