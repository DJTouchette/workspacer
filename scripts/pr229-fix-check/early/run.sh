#!/bin/bash
# run.sh <build> <next|all> [jobs, 5] [logdir]: one pass over bin/<build>. next: what the commit after e8 is to be tried with; all: also the wrong ends, kills and Claude's own beginnings.
# Prints what did not hold; notes.md says which of that is known.
H=$(dirname "$(readlink -f "$0")"); B=$1; J=${3:-5}; export D=${4:-/home/user/rev/logs/early/$B}; export H COV_BIN=/home/user/rev/bin/$B COV_ROOTS=/home/user/rev/roots/early; V=/home/user/rev/venv/bin/python3; mkdir -p $D
{ for h in kill update; do for w in working rest draft ctrls compact; do echo "takenover $h $w 1"; done; done
  for h in taken own; do for r in turn 2 12 30; do echo "record $h $r 1"; echo "record $h $r two 1"; done; for r in turn 2 12; do echo "record $h $r update 1"; echo "record $h $r two update 1"; done; done
  for h in kill update end agentdies; do echo "behind draft $h 8"; echo "behind two $h 8"; done; echo "behind back kill 2"; echo "behind short kill 2"
  echo "mistaken begunwait claude 10"; echo "mistaken begunwait both 8"; echo "mistaken two claude 8"; echo "== part 1 is out"
  for c in okend okstart items twoend same; do for v in claude both engine; do echo "mistaken $c $v 8"; done; done; echo "mistaken cronend claude 3"; echo "mistaken shell claude 4"; echo "mistaken two both 8"
  for c in refuseapp refuse refuseperson refusecron; do echo "own $c claude $([ $c = refusecron ] && echo 3 || echo 10)"; done; for n in 1 2 3 4; do echo "queued equal agentwrote $n"; done
  for x in equal ok signs short3 links; do for t in none kill killnow end agentdies agentwrote never; do echo "queued $x $t 1"; done; done; for g in 0 1 2 3 4 5; do echo "changed $g"; done
  for c in $($V $H/drafts.py list); do case $c in race1?0|race2?0|burst*|plain*|before*|during*|after*|stall*|slow*|person*|size*|compact*|left|home|bs|up|mine|shell|long) echo "drafts $c 1";; esac; done; echo "onebyone 8 15"; for c in compact-esc int-first esc-first; do echo "ends $c 1"; done
  [ "$2" = all ] && { for c in $(python3 $H/works.py list); do for w in none kill update; do echo "works $c $w 1"; done; done; for w in shell agent cron stophook autocompact compact person personfirst person2 clear resume two shellstop cronstop agentstop; do echo "own $w claude 8"; done; }
} | xargs -d '\n' -P $J -I{} bash -c '[ "${1:0:2}" = == ] && { echo "$1"; exit; }; s=${1%% *}; a=${1#* }; p=python3; [ $s = drafts ] && p='$V'; f="$D/${1// /-}.log"; timeout 900 $p $H/$s.py $a > "$f" 2>&1; echo "$1: $(tail -1 "$f" | cut -c1-200)"' _ {} | tee $D/out.txt | grep --line-buffered -v "all held"
echo "== $(grep -c 'all held' $D/out.txt) of $(wc -l < $D/out.txt) held"
