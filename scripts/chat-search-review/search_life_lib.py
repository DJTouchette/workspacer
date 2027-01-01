import sys, glob, subprocess, re
from handoff_rig import *
import search_oracle as o
BAD = []
def find(rig, q):
    r = rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(q))[1]
    return r['results'], r.get('incomplete')
import urllib.parse
def see(rig, phase, ids, must=(), never=(), n=25, agent=None):
    """Markers first (reading a chat brings it up), then the oracle over every chat."""
    for m, id in must:
        t = time.time(); first = None
        while True:
            hits, inc = find(rig, m)
            ok = any(h['session_id'] == id and (agent is None or bool(h.get('agent_id')) == agent) for h in hits)
            if first is None: first = (ok, inc)
            if ok or time.time() - t > 12: break
            time.sleep(.4)
        if not ok or not first[0]:
            silent = not first[1]
            line = '%s: %r %s (first incomplete=%s, now=%s)' % (phase, m, 'NEVER FOUND' if not ok else 'found only after %.1fs%s' % (time.time() - t, ' SILENT' if silent else ''), first[1], inc)
            print(('FAIL ' if not ok or silent else 'late ') + line, flush=True); BAD.append(line) if not ok or silent else None
    for m, id in never:
        hits, _ = find(rig, m)
        bad = [h for h in hits if id in (None, h['session_id'])]
        if bad: BAD.append('%s: %r MUST NOT: %s' % (phase, m, bad[:2])); print('FAIL', BAD[-1], flush=True)
    known = o.chats(rig, ids)
    bad = o.audit(rig, known, o.sampled(known, n))
    BAD.extend(phase + ' ' + b for b in bad)
    print('%-4s %-34s %d chats %d said, %d queries' % ('FAIL' if bad else 'ok', phase, len(known), sum(map(len, known.values())), n), flush=True)
    for b in bad[:6]: print('     ', b, flush=True)
    return known
def over(rig):
    print('TOTAL BAD', len(BAD)); rig.close()
