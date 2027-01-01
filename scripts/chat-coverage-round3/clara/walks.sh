#!/bin/bash
# walks.sh <first seed> <last> [steps] [stream|pty|mixed]: one after the other; keeps the roots of those that failed
cd "$(dirname "$0")"
for i in $(seq $1 $2); do timeout 600 python3 walk.py $i ${3:-26} ${4:-mixed} > walk$i.log 2>&1; tail -1 walk$i.log | grep -q 'all held' && rm -rf /home/user/rev/roots/clara-walk$i-new; done
