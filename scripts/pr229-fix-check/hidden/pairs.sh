#!/bin/bash
# pairs.sh <builds, e.g. "p5 c27"> "<folder.py or own_rows.py with its arguments>"... : each with every build, two at a time
export B=$1 L=/home/user/rev/logs/hidden; shift; cd "$(dirname "$0")"
one() { s=$1; b=$2; n=$(echo $s | tr ' ' - | sed 's/\.py//')-${H_OLDER:-c27}-$b; H_NEXT=$b timeout 420 python3 $s > $L/$n.log 2>&1; { echo "== $n"; grep -E "^hooks|^KNEW|^outside|^delete|^transport|(lost|nowhere) .*\||^its Claude|^SAID|LOOK|^[a-z0-9 ]+ +lost|^FAIL|Traceback|Error|^killed|^after the start" $L/$n.log | cut -c1-700; }; }
export -f one; for s in "$@"; do for b in $B; do echo "$s|$b"; done; done | xargs -P 2 -I{} bash -c 'x="{}"; one "${x%|*}" "${x#*|}"'
