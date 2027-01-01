#!/bin/bash
# COV_BIN=/home/user/rev/bin/<build> all.sh [rounds, 3] [walks, 60] [jobs, 3] [logdir]   (SEED: the first seed of the walks, 1000)
# Every script run of the report for M3 M4 M5 R1 R2 R3 R5 R6 R9 (repro.txt), the extra ones (more.txt), then the walks.
# The build has to lie in /home/user/rev/bin. What is left to look at is printed last; known.txt says what is known.
H=$(dirname "$(readlink -f "$0")"); : ${COV_BIN:?set it to the build under test}; export COV_BIN
N=${1:-3}; W=${2:-60}; J=${3:-3}; D=${4:-/home/user/rev/logs/claude/all-$(basename $COV_BIN)-$(date +%H%M)}; mkdir -p $D
for n in $(seq $N); do sed "s/|/-$n|/" $H/repro.txt $H/more.txt; done | T=${LIMIT:-600} /home/user/rev/batch.sh $J $D/runs | tee $D/runs.out
[ $W -gt 0 ] && $H/walks.sh ${SEED:-1000} $((${SEED:-1000} + W - 1)) $J $D/walks | tee $D/walks.out
echo "== runs: $(grep -c ' FAIL=0 ' $D/runs.out) without a FAIL of $(wc -l < $D/runs.out); walks: $(grep -c 'all held' $D/walks.out 2>/dev/null) held of $W. Left to look at (not in known.txt):"
grep -H '^FAIL\|^Traceback\|SCRIPT' $D/runs/*.log $D/walks/*.log 2>/dev/null | sed "s#^$D/##" | grep -v -f $H/known.txt | cut -c1-400
echo "== known: $(grep -H "^FAIL" $D/runs/*.log $D/walks/*.log 2>/dev/null | sed "s#^$D/##" | grep -c -f $H/known.txt) lines"
