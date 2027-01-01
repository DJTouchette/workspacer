#!/bin/bash
# show.sh <log>...: the lines of these logs that matter, short
for n in "$@"; do echo "--- $n"; grep -v "agent-proxy\|^ok " /tmp/claude-0/s/685939380405/scratchpad/out3/providers/log/$n.txt | cut -c1-${W:-330} | head -${N:-25}; echo "($(grep -c '^ok ' /tmp/claude-0/s/685939380405/scratchpad/out3/providers/log/$n.txt) ok)"; done
