#!/usr/bin/env python3
"""After a power cut: a message to the ended chat through the hub, as the phone
page sends it. How long until it is answered, and with what?   review_powercut.py <provider> [n]"""
from review_lib import *
provider, n = sys.argv[1], int((sys.argv + ['3'])[2]) if len(sys.argv) > 2 else 3
rig = ReviewRig('review-powercut-' + provider); rig.start()
try:
    for i in range(n):
        id = rig.launch(provider, 'SAY ready-word'); rig.has(id, 'ready-word', 100); rig.settled(id)
        # The agents die with the engine.
        rig.serve.kill(); rig.serve.wait()
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if pid != str(rig.fake.pid) and ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): os.kill(int(pid), signal.SIGKILL)
            except (OSError, PermissionError): pass
        time.sleep(1); rig.ws = None; rig.start(); time.sleep(2)
        t = time.time()
        try: said = rig.bus('sessions.sendMessage', {'sessionId': id, 'text': 'SAY after-word', 'resumePaused': True})
        except Exception as e: said = 'REFUSED ' + str(e)
        print('  round %d: mode %s, answered after %.1f s: %s' % (i, rig.row(id).get('mode'), time.time() - t, str(said)[:260])); check('%s round %d: an answer within 5 s' % (provider, i), time.time() - t < 5)
        print('   chat', [str(x)[:60] for k, x in rig.chat(id)])
finally: rig.close()
