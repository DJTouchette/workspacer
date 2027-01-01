#!/bin/bash
# batch.sh <jobs> <logdir> < lines "name|command": runs them side by side, one result line each. Each job needs its own COV_ROOTS, given here.
J=$1; export L=$2; mkdir -p $L
one() { n=${1%%|*}; c=${1#*|}; export COV_ROOTS=/home/user/rev/roots/$n; mkdir -p $COV_ROOTS; s=$(date +%s); timeout ${T:-500} bash -c "$c" > $L/$n.log 2>&1; x=$?; echo "$n exit $x $(( $(date +%s)-s ))s ok=$(grep -c '^ok' $L/$n.log) FAIL=$(grep -cE '^FAIL|True FAIL' $L/$n.log) $(tail -1 $L/$n.log | cut -c1-120)"; grep -qE '^FAIL|True FAIL|Traceback' $L/$n.log || rm -rf $COV_ROOTS; }
export -f one; xargs -d '\n' -P $J -I{} bash -c 'one "$@"' _ {}
