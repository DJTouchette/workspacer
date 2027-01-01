#!/bin/bash
# series.sh <next build> : cases of same_second.py, two at a time.
export H_NEXT=$1 L=/home/user/rev/logs/hidden; cd "$(dirname "$0")"
one() { o=$1; shift; n=same-$(echo $* | tr ' ' -)-$o-$H_NEXT; H_OLDER=$o timeout 300 python3 same_second.py $* > $L/$n.log 2>&1; echo "$n ok=$(grep -c '^ok' $L/$n.log) FAIL=$(grep -c '^FAIL' $L/$n.log) $(tail -1 $L/$n.log | cut -c1-600)"; }
export -f one
cases() { for c in "1 handclear onlyhand" "1 nohand twice" "2 nohand" "2 nohand one" "3 nohand" "2 handclear"; do echo "c27 $c"; echo "d86 $c"; done
          for c in "2 nohand twice" "3 nohand twice" "2 hand" "3 handclear" "2 handclear onlyhand" "1 handclear"; do echo "c27 $c"; done; }
cases | xargs -P 2 -I{} bash -c 'one {}'
