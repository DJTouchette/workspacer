"""Starts a kept data folder again and repeats a search. reopen.py <folder above the rig's> <rig name> <query>..."""
import sys; sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
from rig import *
rig = Rig(sys.argv[2], fresh=False); rig.start()
try:
    for _ in range(3):
        for q in sys.argv[3:]:
            r = rig.bus('sessions.search', {'query': q}); print(q, len(r['results']), {k: v for k, v in r.items() if k not in ('results', 'next')}); 
        time.sleep(3)
finally: rig.close()
