#!/usr/bin/env python3
"""What the CPU time of looks at 300 chats goes to.  profile.py ENGINE(with symbols) HOME [LOOKS] -> share of samples in which each function of the engine is on the stack."""
import sys, os, time, subprocess, collections, re, glob
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine
perf = sorted(glob.glob('/usr/lib/linux-tools-*/perf'))[0]; looks = int(sys.argv[3]) if len(sys.argv) > 3 else 8
e = Engine(sys.argv[1], sys.argv[2]); data = sys.argv[2] + '/perf.data'
try:
    at = os.path.getsize(e.log)
    while open(e.log, errors='replace').read().count('are up to their transcripts') < 1 or e.search('zzqxv')[2].get('incomplete'): time.sleep(1)
    time.sleep(6)
    while e.cpu() - (c := e.cpu()) > 0: time.sleep(1)
    time.sleep(8); c = e.cpu()
    p = subprocess.Popen([perf, 'record', '-q', '-e', 'cpu-clock', '-F', '997', '--call-graph', 'dwarf,16384', '-o', data, '-p', str(e.p.pid)]); time.sleep(1)
    for _ in range(looks): time.sleep(5.2); print('look', round(e.search('needle1500')[0]), 'ms', end=' ')
    print('cpu ms a look', round((e.cpu() - c) / looks * 1000)); p.send_signal(2); p.wait()
finally: e.stop()
t = subprocess.run([perf, 'script', '--no-inline', '-i', data, '-F', 'comm,ip,sym'], capture_output=True, text=True, errors='ignore').stdout
n, c = 0, collections.Counter()
for st in t.split('\n\n'):
    l = st.strip().split('\n')
    if len(l) < 2: continue
    n += 1; names = set()
    for x in l[1:]:
        if 'tokio' in x.split('claudemon')[0]: continue
        m = re.findall(r'(?:\d+([a-z_A-Z][a-zA-Z_0-9]*?)(?=\d|Nt|NC|B\d|E|0|$))', x)
        for f in ('source_transcript', 'rollout_of', 'files_with_name', 'child_rollouts', 'child_files', 'is_up_to', 'replayed', 'unnamed', 'saved_place', 'is_all_of', 'note_read', 'history_rows', 'bring_up_one', 'bring_up_children', 'files_of', 'import_chat', 'chat_import6import', 'path_is_allowed', 'allowed_roots', 'is_driven', 'chat_import4pass', '6search', 'finish_task_switch', 'futex', 'statx', 'pread', 'readlink'):
            if f in x: names.add(f)
    c.update(names)
print(n, 'samples'); [print('%5.1f%% %s' % (100 * k / n, f)) for f, k in c.most_common()]
os.remove(data)
