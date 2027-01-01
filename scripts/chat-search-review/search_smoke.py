"""One chat with each real agent, odd text in it, then the oracle; again after a kill.  search_smoke.py [provider...]"""
import sys
from rig import *; import search_oracle as o
rig = Rig('search-smoke'); ids = {}
ODD = 'SAY Straße café 東京タワー "retry webhook" fn main() { x::<u8>(42) } ÉTÉ Ёлка'
try:
    rig.start()
    for p in sys.argv[1:] or ['claude', 'codex', 'copilot', 'pi', 'acp', 'antigravity']:
        try:
            ids[p] = rig.launch(p, ODD + ' ' + p)
        except Exception as e: print(p, 'LAUNCH', str(e)[:300], flush=True)
    for p, s in ids.items(): print(p, 'answered', rig.has(s, '東京タワー', 30), 'settled', rig.settled(s, 10), flush=True)
    for phase in ('live', 'after kill'):
        if phase == 'after kill': rig.restart()
        print(phase, 'indexed', o.until_indexed(rig, 30))
        known = o.chats(rig, ids.values()); print({p: len(known[s]) for p, s in ids.items()})
        bad = o.audit(rig, known, o.sampled(known, 40) + ['strasse', '東京', 'ete', '"retry webhook"', '42', 'ёлка'])
        print(phase, 'problems', len(bad)); [print('  ', b) for b in bad[:12]]
finally: rig.close()
