#!/usr/bin/env python3
"""What one search that looks at 300 chats asks of the system.  trace.py ENGINE HOME: strace -f of a whole look (waited for, also behind the answer)."""
import sys, os, time, subprocess, collections, re
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine
e = Engine(sys.argv[1], sys.argv[2]); at = os.path.getsize(e.log)
try:
    while e.search('zzqxv')[2].get('incomplete'): time.sleep(1)
    time.sleep(22)
    out = sys.argv[2] + '/strace.look'
    p = subprocess.Popen(['strace', '-f', '-y', '-o', out, '-p', str(e.p.pid)], stderr=subprocess.DEVNULL); time.sleep(1.5)
    e.search('needle1500'); time.sleep(5); p.terminate(); p.wait()
    t = open(out).read(); n = collections.Counter(re.findall(r'^\d+\s+(\w+)\(', t, re.M)); print(sum(n.values()), 'calls', n.most_common(12))
    st = collections.Counter(re.sub(r'.*/(\.codex/sessions|\.codex|\.claude/projects|\.workspacer|data)(/.*)?$', r'\1', x) for x in re.findall(r'statx\([^"]*"([^"]*)"', t)); print('statx', st.most_common(6))
    dirs = len(re.findall(r'statx\([^"]*"[^"]*\.codex/(?:archived_)?sessions[^"]*(?<!\.jsonl)"', t)); print('of these on Codex folders', dirs)
    by = collections.Counter()
    for f, k in re.findall(r'p?read(?:64)?\(\d+<([^>]*)>.* = (\d+)$', t, re.M): by[re.sub(r'.*/(rollout-|[0-9a-f]{8}-)[^/]*jsonl', r'\1*.jsonl', f).split('/')[-1]] += int(k)
    print('bytes read', by.most_common(6)); print('files opened', collections.Counter(re.findall(r'openat\([^"]*"[^"]*?(\.\w+)", ', t)).most_common(5))
finally: e.stop()
