#!/bin/bash
# strays.sh <next build> "<flow> [opts]"... : each with c27 (H_OLDER) before it, two at a time
export H_NEXT=$1 L=/home/user/rev/logs/hidden; shift; cd "$(dirname "$0")"
one() { n=strays-$(echo $1 | tr ' ' -)-${H_OLDER:-c27}-$H_NEXT; timeout 400 python3 strays.py $1 > $L/$n.log 2>&1; echo "== $n"; sed -n '/^SAID/,$p;/Traceback/,$p;/^hooks/p' $L/$n.log | cut -c1-900; }
export -f one; printf '%s\n' "$@" | xargs -P 2 -I{} bash -c 'one "{}"'
