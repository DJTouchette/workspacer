#!/usr/bin/env python3
"""How long a start takes, and what it does to made-up rows an older build may
leave. COV_BIN=... start_time.py <sessions> <that were cleared> <hooks each>
Besides: provider NULL and '', paths with spaces, quotes, no folder, another
account's, a first file that is not there, hooks that are no JSON."""
import os, sys
os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/hidden')
sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
n, cleared, each = map(int, sys.argv[1:4]); build = os.path.basename(BIN); rig = IdaRig('start-%s-%s' % ('-'.join(sys.argv[1:]), build)); u = lambda s: str(uuid.uuid5(uuid.NAMESPACE_OID, s))
def start(): t = time.time(); rig.start(); return time.time() - t
try:
    rig.seed(); c = rig.db(); cols = [r[1] for r in c.execute('pragma table_info(sessions)')]; now = int(time.time()); d = rig.projects(); ev = []
    def add(id, path, at=now - 600, **more):
        row = dict(id=id, name='p', project='p', cwd=rig.project, worktree_path=rig.project, state='working', created_at=at - 100, last_event_at=at, tool_call_count=1, transcript_path=path, provider='claude', transport='pty', first_prompt='x', user_prompt_count=1, ended_at=at, config_root=rig.home + '/.claude'); row.update(more); row = {k: v for k, v in row.items() if k in cols}
        c.execute('insert into sessions (%s) values (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values()))
    hook = lambda id, at, kind, path, **p: ev.append((id, at, kind, json.dumps(dict(p, transcript_path=path))))
    for i in range(n):
        id, b, at = u('s%d' % i), u('b%d' % i), now - 90000 - 60 * i; f = d + '/%s.jsonl'; add(id, f % (b if i < cleared else id), at); hook(id, at - 90, 'SessionStart', f % id, source='startup')
        if i < cleared: hook(id, at - 50, 'SessionEnd', f % id, reason='clear'); hook(id, at - 50, 'SessionStart', f % b, source='clear')
        for k in range(each): hook(id, at - 40, 'PostToolUse', f % id, tool_name='Bash')
    odd = {}
    def strange(name, path, mk=True, hooks=True, **more):
        w = now - 20000 - 60 * len(odd)
        id, b = u('odd' + name), u('oddb' + name); p = path % b; q = path % id; odd[name] = (id, p); add(id, p, **more)
        for z in () if name == 'relative' else (p, q) if mk else (p,):
            try: os.makedirs(os.path.dirname(z), exist_ok=True); t = Tree(name + z[-9:-6]); t.reply(t.user(None)); open(z, 'w').write(t.lines())
            except OSError as e: print(name, e)
        if hooks: hook(id, w, 'SessionEnd', q, reason='clear'); hook(id, w, 'SessionStart', p, source='clear')
    base = rig.home + '/.claude/projects'; strange('null', d + '/%s.jsonl', provider=None); strange('empty', d + '/%s.jsonl', provider=''); strange('quotes', base + '/-a "b\' c ü/%s.jsonl'); strange('nofirst', d + '/%s.jsonl', mk=False); strange('nofirst-nohooks', d + '/%s.jsonl', mk=False, hooks=False); strange('nohooks', d + '/%s.jsonl', hooks=False); strange('relative', '%s.jsonl', mk=False); strange('codex', d + '/%s.jsonl', provider='codex'); strange('badlist', d + '/%s.jsonl', earlier_transcripts='{no list')
    ev.append((odd['null'][0], now - 640, 'SessionStart', 'no json {'))
    c.executemany('insert into events (session_id, timestamp, event_type, payload_json) values (?,?,?,?)', ev); c.commit(); c.close(); print('%s: %d sessions, %d cleared, %d hooks' % (build, n, cleared, len(ev)))
    for k in range(3): print('start %d: %.2f s' % (k + 1, start())); rig.stop()
    c = rig.db(); moved = 0
    for i in range(cleared): moved += c.execute('select transcript_path from sessions where id=?', (u('s%d' % i),)).fetchone()[0] != d + '/%s.jsonl' % u('b%d' % i)
    print('sent back to the first:', moved, 'of', cleared)
    for name, (id, p) in odd.items():
        r = c.execute('select * from sessions where id=?', (id,)).fetchone(); print('%-16s %-10s list %s' % (name, 'kept' if r['transcript_path'] == p else 'moved', ([os.path.basename(x)[:6] for x in json.loads(r['earlier_transcripts'])] if 'earlier_transcripts' in r.keys() and r['earlier_transcripts'] and name != 'x' and r['earlier_transcripts'][0] == '[' else None)))
    c.close(); print('panicked', open(rig.root + '/serve.log').read().count('panicked'), [l[:160] for l in open(rig.root + '/serve.log') if 'left its sessions' in l][:2])
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
