#!/bin/bash
# lanes.sh: runs the lines of queue.txt ("T=secs TAG=x script args") one after the other
while read -r l; do [ -n "$l" ] && env $(echo "$l" | grep -oE '^([A-Z_]+=[^ ]+ )+') ./run.sh $(echo "$l" | sed -E 's/^([A-Z_]+=[^ ]+ )+//'); done < $1
echo done >> log/$1.done
