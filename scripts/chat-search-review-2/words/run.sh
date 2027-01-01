#!/bin/bash
# run.sh script.py args...: with the kit's environment and my data folder; output to log/<script>.txt
export S=/tmp/claude-0/s/685939380405/scratchpad; . $S/kit/env.sh; export COV_ROOTS=$S/roots/words PYTHONPATH=$S/kit:$S/out/words PYTHONUNBUFFERED=1
mkdir -p $S/out/words/log; f=$S/out/words/$1; [ -f $f ] || f=$S/kit/$1; n=$(basename $1 .py); shift
timeout --foreground -s INT ${T:-280} python3 $f "$@" > $S/out/words/log/$n${TAG:-}.txt 2>&1; echo "exit $?" >> $S/out/words/log/$n${TAG:-}.txt
