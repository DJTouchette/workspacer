#!/bin/bash
# recheck.sh <build> [runs=3] [jobs=3]: every finding of REPORT.md again on /home/user/rev/bin/<build>; the last lines are the runs that failed.
# Not in it, as they take long: settle/huge_turn.py 10400 (P6), claude/all.sh (the whole Claude part), walks/walk.py.
B=$1; N=${2:-3}; J=${3:-3}; H=$(cd "$(dirname "$0")" && pwd); export COV_BIN=/home/user/rev/bin/$B; L=/home/user/rev/logs/recheck-$B
run() { echo "rc-$B-$1-$k|export COV_BIN=$COV_BIN; $3 cd $H/$2"; }
for k in $(seq $N); do
  for t in stream pty; do
    run p1-$t "walks; python3 interrupted.py $t unique 2"; run p1t-$t "walks; python3 interrupted.py $t turn 2"; run late-$t "walks; python3 late_item.py $t unique"
    for m in stopres kill nextjoin idle "ended nextjoin"; do run p2-${m// /-}-$t "history; python3 midfork.py $t $m"; done
    for m in "" far "far twice" preback; do run p3-${m// /-}-$t "history; python3 backcall.py $t $m"; done
    run p3b-$t "settle; python3 revert_first.py $t first"; run p5-$t "settle; python3 go_on.py $t"
    run p7-$t "others; python3 cut_call.py $t agent"; run p7b-$t "others; python3 cut_call.py $t both"
    run p10-$t "walks; python3 bg_twice.py $t 1 2 end"; run p11-$t "walks; python3 split_answer.py $t"
    run long-$t "walks; python3 interrupted.py $t unique 20"; run mark-$t "settle; python3 compact_wait.py $t later"; run id-$t "settle; python3 message_id.py $t"
    for o in c27 d86; do run c1-$o-$t "claude; python3 r3_resume.py $o $t"; done
  done
  run p4 "settle; python3 rolled_back.py" "export COV_CLIS=/home/user/rev/cli149/node_modules/.bin;"
  run p8 "others; python3 fork_base.py full_resume"; run p8b "others; python3 fork_base.py cut"; run p9 "others; python3 resume_kill.py codex"
  run unsaved "settle; python3 unsaved_long.py"; run c2 "claude; python3 error_kill.py stream 5"; run c3 "settle; python3 rewind_other.py"; run c3c "settle; python3 rewind_other.py control"
done | "$H/batch.sh" "$J" "$L" | tee "$L.out"
echo "== not clean:"; grep -v "exit 0 .*FAIL=0" "$L.out"
