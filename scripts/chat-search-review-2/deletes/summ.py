"""Sums up log/mix_*.txt: runs, and every run in which anything was left.   summ.py FILE..."""
import json, sys
for f in sys.argv[1:]:
    runs = [json.loads(l) for l in open(f) if l.startswith('{')]; dirty = []
    for r in runs:
        looks = {k: v for k, v in r.items() if (k.endswith(' s') or k.startswith(('everywhere', 'stopped', 'killed', 'next'))) and k not in ('log emptied after last delete, s',)}
        bad = {k: v for k, v in looks.items() if v != 'clean'}
        un = {k: v for k, v in r['unused'].items() if not isinstance(v, str) and (v['orphans'] or set(v['kinds']) - {'freeblock'} or v['dirty'] > 1)}
        if bad or un or r['back'] or r['integrity'] != 'ok': dirty.append((r['run'], json.dumps([bad, un, r['back'], r['integrity']])[:700]))
    print(f, 'runs', len(runs), 'not clean', len(dirty), 'deleted', sum(r['deleted'] for r in runs), 'log emptied last, s after the last delete: max', max((r['log emptied after last delete, s'] or [99])[-1] for r in runs), 'logs kept after stop', sum(bool(r['log_after_stop'].get('chats.db-wal')) for r in runs), 'not indexed', [r['indexed'] for r in runs if isinstance(r['indexed'], str)][:2])
    for d in dirty: print('  ', *d)
