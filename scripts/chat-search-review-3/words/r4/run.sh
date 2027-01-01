#!/bin/bash
# run.sh script.py args...: with the kit's environment and my data folder; output to log/<script>.txt
export S=/tmp/claude-0/s/685939380405/scratchpad; . $S/kit/env.sh; export COV_ROOTS=$S/roots/r3/words PYTHONPATH=$S/kit:$S/out3/words/r4 PYTHONUNBUFFERED=1
export COV_BIN=${COV_BIN:-$S/bin/r4/dev}
mkdir -p $S/out3/words/r4/log; f=$S/out3/words/r4/$1; [ -f $f ] || f=$S/kit/$1; n=$(basename $1 .py); shift
timeout --foreground -s INT ${T:-280} python3 $f "$@" > $S/out3/words/r4/log/$n${TAG:-}.txt 2>&1; echo "exit $?" >> $S/out3/words/r4/log/$n${TAG:-}.txt
