#!/bin/bash
# ends what a script of mine left running: every process whose HOME or arguments are in my roots
for p in $(ps -eo pid=); do cat /proc/$p/environ 2>/dev/null | tr '\0' '\n' | grep -q "^HOME=/tmp/claude-0/s/685939380405/scratchpad/roots/r3/words/" && kill -9 $p; done
for p in $(ps -eo pid,args | grep "scratchpad/roots/r3/words/" | grep -v grep | awk '{print $1}'); do kill -9 $p; done; true
