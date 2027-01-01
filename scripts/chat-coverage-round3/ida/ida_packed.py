#!/usr/bin/env python3
"""Codex rollouts that Codex compressed (.jsonl.zst) and that are damaged in
many ways, and plain ones: is each told of with its reason, do the others go on,
is nothing left behind, does a repaired one import.   ida_packed.py"""
from ida_lib import *
from ida_zst import packed, frame


def main():
    rig = IdaRig('ida-packed')
    rig.start(); first = rig.launch('codex', 'TOOL echo templ-tool\nSAY templ-answer'); assert rig.has(first, 'templ-answer'); rig.settled(first); rig.end(first); time.sleep(1); rig.stop()
    side = rig.home + '/.workspacer/codex-threads/%s.json'; thread = json.load(open(side % first))['thread_id']; real = glob.glob(rig.home + '/.codex/sessions/*/*/*/*.jsonl')[0]; text = open(real).read(); dir = os.path.dirname(real)
    os.makedirs(dir, exist_ok=True); cases = {}
    def make(name, write, plain=False, **more):
        id = str(uuid.uuid4()); t = str(uuid.uuid4()); body = text.replace(thread, t).replace('templ', name).replace(first, id).encode()
        path = dir + '/' + os.path.basename(real).replace(thread, t) + ('' if plain else '.zst'); json.dump({'access': 'yolo', 'thread_id': t}, open(side % id, 'w')); write(path, body)
        rig.add(id, 'codex', age=len(cases), prompts=0, **(more.get('row') or {})); cases[name] = (id, path, body); return id
    def put(change): return lambda path, body: open(path, 'wb').write(change(body))
    mb = 1 << 20; last = lambda b: b.rstrip(b'\n').rfind(b'\n') + 1
    make('good', put(packed)); make('goodraw', put(lambda b: frame([b])))
    make('half', put(lambda b: packed(b)[:len(packed(b)) // 2])); make('halfraw', put(lambda b: frame([b])[:len(b) // 2])); make('lastbyte', put(lambda b: packed(b)[:-1]))
    make('garbage', put(lambda b: os.urandom(5000))); make('empty', put(lambda b: b'')); make('flipped', put(lambda b: (lambda p: p[:900] + bytes([p[900] ^ 255]) + p[901:])(packed(b))))
    make('bomb', put(lambda b: frame([b, (b' ', 3 << 30)]))); make('isdir', lambda p, b: os.mkdir(p)); make('dangling', lambda p, b: os.symlink('/nonexistent/x', p))
    make('nultail', put(lambda b: packed(b + b'\0' * 4096))); make('nothing', put(lambda b: packed(b'')))
    # Plain ones.
    P = dict(plain=True)
    make('plain', put(lambda b: b), **P); make('plainnul', put(lambda b: b + b'\0' * 4096), **P); make('plaincut', put(lambda b: b[:last(b) + 40]), **P); make('plainbad', put(lambda b: b.replace(b'"timestamp"', b'"times\xff\xfetamp"', 3)), **P)
    make('hugeline', put(lambda b: b[:last(b)] + b'{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"' + b'x' * (60 * mb) + b'"}]}}\n' + b[last(b):]), **P)
    make('deep', put(lambda b: b[:last(b)] + b'{"type":"event_msg","payload":' + b'[' * 2000000 + b']' * 2000000 + b'}\n' + b[last(b):]), **P)
    make('types', put(lambda b: b[:last(b)] + b''.join(json.dumps(x).encode() + b'\n' for x in [1, None, [], 'x', {'type': 5}, {'type': 'response_item', 'payload': 7}, {'type': 'response_item', 'payload': {'type': 'message', 'role': [], 'content': 'x'}}, {'type': 'response_item', 'payload': {'type': 'function_call', 'call_id': 9, 'name': {}, 'arguments': []}}, {'type': 'event_msg', 'payload': {'type': 'item_completed', 'item': 3}}]) + b[last(b):]), **P)
    def copied(name, write):
        id = make(name, write); _, path, body = cases[name]; copy = rig.root + '/data/transcripts/codex/%s.jsonl' % id; open(copy, 'wb').write(body); c = rig.db(); c.execute('update sessions set transcript_copy=? where id=?', (json.dumps(dict(copy=copy, original=path[:-4], size=len(body), mtime_ms=1, copied_at=1)), id)); c.commit(); c.close()
    copied('copied', put(lambda b: os.urandom(999)))
    good = {'good', 'goodraw', 'plain', 'plainnul', 'plaincut', 'plainbad', 'hugeline', 'deep', 'types', 'copied', 'nultail'}
    try:
        t = time.time(); rig.start(); first_wait = rig.import_all(300); print('import took %.0f s' % (time.time() - t)); failed = {f['session_id']: f['why'] for f in first_wait['failed']}; print({k: v for k, v in first_wait.items() if k != 'failed'})
        for name, (id, path, body) in cases.items():
            got = [str(x) for _, x in rig.saved(id)]; has = '%s-answer' % name in got; note = rig.one('select state, why from imports where session_id=?', id)
            check(has == (name in good) and (id in failed) == (name not in good), name, '') if name in good or True else None
            print('       %s; told: %s; note %s' % ([g[:30] for g in got], failed.get(id), note))
        check(not glob.glob(rig.root + '/data/transcripts/unpacked*'), 'the unpack folder is gone'); print('reading:', rig.one('select * from reading')); print('temp:', [f for f in os.listdir('/tmp') if 'rollout' in f or 'wks' in f])
        print('cli:', rig.cli('import-chats').stdout[-1500:])
        # Opened by the user: what is he told?
        for name in ('half', 'bomb', 'isdir', 'dangling'): print('   opened', name, str(rig.http('GET', '/sessions/%s/conversation' % cases[name][0]))[:200])
        for name, (id, path, body) in cases.items():
            if name in good: continue
            os.rmdir(path) if name == 'isdir' else os.remove(path); open(path, 'wb').write(packed(body))
        s = rig.import_all(200); print('after the repair:', s); [check('%s-answer' % n in str(rig.saved(c[0])), n + ' imports once repaired', rig.saved(c[0])) for n, c in cases.items() if n not in good]
        check(not glob.glob(rig.root + '/data/transcripts/unpacked*'), 'the unpack folder is gone')
    finally: rig.close(); report('packed')


main()
