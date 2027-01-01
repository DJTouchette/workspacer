#!/bin/bash
# run.sh <log name> <script> [args]: run one of these scripts in the kit's clean environment; output to log/<log name>.txt. BINV=fc for round 1's build.
export COV_ROOTS=/tmp/claude-0/s/685939380405/scratchpad/roots/r3/providers; source /tmp/claude-0/s/685939380405/scratchpad/kit/env.sh
D=$S/out3/providers; export PYTHONPATH=$D:$K COV_BIN=$S/bin/${BINV:-r4}/dev PYTHONDONTWRITEBYTECODE=1
n=$1; shift; cd $D; timeout -s INT -k 20 ${LIMIT:-280} python3 "$@" > $D/log/$n.txt 2>&1; echo "== $n: exit $?, $(grep -c FAIL $D/log/$n.txt) FAIL, $(tail -1 $D/log/$n.txt)"
