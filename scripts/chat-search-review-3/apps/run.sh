# run.sh <version> <log> <timeout> <script> args...   (version: r3, head, main). Keeps its data folder; the end of each serve.log is copied to log/.
S=/tmp/claude-0/s/685939380405/scratchpad; source $S/kit/env.sh; v=$1; log=$2; t=$3; shift 3
export COV_ROOTS=$S/roots/r3/apps/$log COV_SHOTS=$S/shots/r3apps PYTHONPATH=$S/kit COV_BIN=$S/bin/$v/dev; mkdir -p $COV_ROOTS
cd $S/out3/apps; timeout $t python3 "$@" > log/$log.log 2>&1
for f in $COV_ROOTS/*/serve.log; do tail -c 20000 $f > log/$log.serve; done
