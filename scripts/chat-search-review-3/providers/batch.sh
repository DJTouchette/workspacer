#!/bin/bash
# batch.sh <file>: each line of it is the arguments of run.sh; two at a time
xargs -P ${P:-2} -L 1 /tmp/claude-0/s/685939380405/scratchpad/out3/providers/run.sh < $1
