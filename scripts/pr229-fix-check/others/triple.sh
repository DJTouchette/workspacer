#!/bin/bash
# p8, p7, c27 right after one another, twice, only when the machine is quiet.
L=/home/user/rev/logs/others8/tri; mkdir -p $L; O=/home/user/workspacer/scripts/pr229-fix-check/others
quiet() { for i in $(seq 18); do [ $(cut -d. -f1 /proc/loadavg) -lt 10 ] && return; sleep 10; done; }
for r in 1 2; do for p in codex claude "pi rpc" copilot antigravity opencode; do quiet; for v in p8 p7 c27; do n=$v-${p// /-}-$r; export COV_ROOTS=/home/user/rev/roots/o8-tri-$n; mkdir -p $COV_ROOTS
echo "$n load before $(cut -d' ' -f1 /proc/loadavg)" > $L/$n.log; COV_STANDIN=1 COV_TREE=/home/user/rev/p8 COV_BIN=/home/user/rev/bin/$v timeout 560 python3 -W ignore $O/fast.py $p n=15 words=25000 >> $L/$n.log 2>&1; echo "load after $(cut -d' ' -f1 /proc/loadavg)" >> $L/$n.log; echo "$n $(grep '^==' $L/$n.log)"; rm -rf $COV_ROOTS; done; done; done; 
for r in 1 2; do for p in "claude n=1 words=40000 cut" "codex n=1 words=40000 cut" "opencode n=1 words=40000 cut" "acp n=1 words=40000 cut"; do quiet; for v in p8 p7 c27; do n=real-$v-$(echo $p | tr ' =' '--')-$r; export COV_ROOTS=/home/user/rev/roots/o8-tri-$n; mkdir -p $COV_ROOTS
echo "$n load before $(cut -d' ' -f1 /proc/loadavg)" > $L/$n.log; COV_TREE=/home/user/rev/p8 COV_BIN=/home/user/rev/bin/$v timeout 560 python3 -W ignore $O/fast.py $p >> $L/$n.log 2>&1; echo "$n $(grep '^==' $L/$n.log) $(grep 'interrupt:' $L/$n.log)"; rm -rf $COV_ROOTS; done; done; done; echo TRIPLES DONE
