#!/bin/bash
# CPU profile of 8 looks at 300 chats: perf.sh ENGINE(with symbols) HOME
P=$(ls /usr/lib/linux-tools-*/perf | head -1)
python3 - "$1" "$2" "$P" <<'PY'
import sys, os, time, subprocess
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine
e = Engine(sys.argv[1], sys.argv[2])
try:
    time.sleep(14)
    while e.search('zzqxv')[2].get('incomplete'): time.sleep(1)
    p = subprocess.Popen([sys.argv[3], 'record', '-q', '-e', 'cpu-clock', '-F', '499', '--call-graph', 'dwarf,16384', '-o', sys.argv[2] + '/perf.data', '-p', str(e.p.pid)])
    time.sleep(1)
    for _ in range(4): time.sleep(5.2); print('look', round(e.search('needle1500')[0]), 'ms')
    p.send_signal(2); p.wait()
finally: e.stop()
PY
$P report -i "$2/perf.data" --no-children -g none --percent-limit 1.5 --stdio 2>/dev/null | grep -v '^#' | head -25
echo == by caller; $P report -i "$2/perf.data" --children -g none --stdio 2>/dev/null | grep -E 'claudemon::' | head -40
