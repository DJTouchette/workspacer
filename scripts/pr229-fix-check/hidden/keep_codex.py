#!/usr/bin/env python3
"""Codex chats 99 days old, some without their rollout, then tool output and chats of 30 days go.   H_NEXT=e6 keep_codex.py"""
from keep import *
b = NEXT; f = F('keepcodex-' + b, 'c27'); rig = f.rig; use(b)
def cx(n, how='stream'): s = S(rig, n, how); s.sent = {}; w, t = s.prompt(); put(s, w, t); s.id = rig.launch('codex', t, transport=how); say_(answered(rig, w), n + ' begun'); time.sleep(2); rig.settled(s.id, 10); f.add(s, n); return s
def chat(s): return [w for k, t in texts(rig, s.id) for w in words(k, t)]
try:
    rig.start(); ss = [cx('xa'), cx('xb'), cx('xc'), cx('xn')]; [say(s, False) for s in ss]; [rig.end(s.id) for s in ss]; time.sleep(2); roll = {s.label: [p for p in glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True) if any(w in open(p).read() for w in s.chat)] for s in ss}; print('  rollouts', {k: len(v) for k, v in roll.items()}); rig.stop(); older(rig, [s.id for s in ss[:3]], 99)
    for s in ss[:3]:
        for p in roll[s.label]:
            at = os.path.getmtime(p) - 99 * DAY; x = re.sub(r'(?<="timestamp":")(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+Z)', lambda m: time.strftime('%Y-%m-%dT%H:%M:%S', time.gmtime(calendar.timegm(time.strptime(m[1], '%Y-%m-%dT%H:%M:%S')) - 99 * DAY)) + m[2], open(p).read()) if p not in done_ else open(p).read(); open(p, 'w').write(x); os.utime(p, (at, at))
    os.rename(roll['xb'][0], rig.root + '/away.jsonl')
    # xc is not whole: of its chat only the first half was saved, and the rollout is gone
    c = chats(rig, 'select rowid r, seq from chats where session_id=?', ss[2].id)[0]; half = c['seq'] // 2; chats(rig, 'delete from items where chat=? and id>?', c['r'], half, write=True); os.remove(roll['xc'][0])
    rig.start(); import_all(rig); time.sleep(1); print('  import', rig.http('GET', '/chats/import')[1]); had = {s.label: chat(s) for s in ss}; print('  chats', had); up(f); keep(rig, 0, 30); say_({s.label: chat(s) for s in ss} == had, 'words stay when tool output goes'); up(f); keep(rig, 30); got = listing(f, 'after 30 days', ss); up(f); import_all(rig); time.sleep(1); listing(f, 'a start, an import', ss); say_(got['xn'] == 'kept' and chat(ss[3]) == had['xn'], 'the new one is whole'); panics(rig)
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
