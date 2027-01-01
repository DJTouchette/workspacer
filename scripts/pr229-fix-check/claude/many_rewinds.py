#!/usr/bin/env python3
"""A stopped session of two transcripts, the first of <mb> MB with <n> rewinds in it: how long does the import take, and
is it right?   many_rewinds.py [n, 40] [mb, 20] [one]    one: without the second transcript"""
import sys
sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
n = int((sys.argv[1:] or ['40'])[0]); mb = float((sys.argv[2:] or ['20'])[0]); rig = IdaRig('manyrew-%d-%s' % (n, os.path.basename(rig_module.BIN)))
try:
    rig.seed(); id, other = str(uuid.uuid4()), str(uuid.uuid4()); rows = []; t0 = int(time.time()) - 9000
    def row(kind, parent, **more): u = str(uuid.uuid4()); rows.append(dict(dict(parentUuid=parent, isSidechain=False, type=kind, uuid=u, timestamp='%sZ' % time.strftime('%Y-%m-%dT%H:%M:%S.000', time.gmtime(t0 + len(rows) // 10)), sessionId=id, cwd='/x', version='2.1.358'), **more)); return u
    def say(p, w): return row('user', p, message=dict(role='user', content=w))
    def answer(p, w): return row('assistant', p, message=dict(id='msg_' + uuid.uuid4().hex, type='message', role='assistant', model='m', content=[dict(type='text', text=w)]))
    tip = row('system', None, subtype='turn_duration', durationMs=5); want = []
    for k in range(n): keep = answer(say(tip, 'keep-%d' % k), 'kept-%d' % k); want += ['keep-%d' % k, 'kept-%d' % k]; answer(say(keep, 'gone-%d' % k), 'went-%d' % k); tip = keep
    last = answer(say(tip, 'last'), 'said'); want += ['last', 'said']; pad = 'y' * 4000
    with open(rig.file_of(id), 'w') as f:
        each = int(mb * 1e6 / 4300 / len(rows)) + 1
        for r in rows:
            f.write(json.dumps(r) + '\n')
            for _ in range(each): f.write(json.dumps(dict(type='attachment', uuid=str(uuid.uuid4()), parentUuid=r['uuid'], isSidechain=False, timestamp=r['timestamp'], attachment=dict(type='hook', x=pad))) + '\n')
    more = {}
    if 'one' not in sys.argv:
        rows = []; u = say(row('system', None, subtype='turn_duration', durationMs=5), 'second'); answer(u, 'file'); want += ['second', 'file']
        for r in rows: r['timestamp'] = time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(t0 + 8000))
        open(rig.file_of(other), 'w').write(''.join(json.dumps(r) + '\n' for r in rows)); more = dict(earlier_transcripts=json.dumps([rig.file_of(id), rig.file_of(other)]))
    rig.add(id, path=rig.file_of(other if more else id), **more); small = str(uuid.uuid4()); b = Tree('small'); top = b.row_root = b._row('system', None, subtype='turn_duration', durationMs=5); b.reply(b.user(top)); open(rig.file_of(small), 'w').write(b.lines()); rig.add(small, path=rig.file_of(small))
    import threading; waited = []
    def beside(): time.sleep(.7); at = time.time(); r = rig.http('GET', '/sessions/%s/conversation' % small, timeout=500)[1]; waited.append((time.time() - at, len(r.get('items', []))))
    rig.start(); th = threading.Thread(target=beside); th.start(); t = time.time(); got = [i.get('text') for i in rig.http('GET', '/sessions/%s/conversation?limit=100000' % id, timeout=500)[1].get('items', [])]; took = time.time() - t
    while got != want and time.time() - t < 400 and len(got) < len(want): time.sleep(1); got = [i.get('text') for i in rig.http('GET', '/sessions/%s/conversation?limit=100000' % id, timeout=500)[1].get('items', [])]
    th.join(); print('another small chat, opened meanwhile: %.1f s, %d items' % waited[0])
    print('%d rewinds, %.0f MB: opened in %.1f s, whole after %.1f s' % (n, os.path.getsize(rig.file_of(id)) / 1e6, took, time.time() - t)); check(got == want, 'the chat is right', '%d for %d: %s' % (len(got), len(want), got[:12]))
finally: rig.close(); report('many rewinds')
