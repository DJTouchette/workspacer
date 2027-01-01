#!/bin/bash
# mixed.sh <build>: what store/mixed_up.rs does to an older build's rows, and to
# its own. Two rigs at a time, half an hour. The controls (c27 to c27) are the
# logs of an earlier run: `mixed.sh c27` makes them anew.
cd "$(dirname "$0")"; F=(); O=()
for f in "clear other idle" "branch other idle" "clear other before" "clear other after" "clear other near" "clear other gone" "resumehand other idle" "branch other after" "clear later idle" "branch later idle" "resumehand later idle" \
         "clear hand idle" "clear hand gone" "clear hand before" "clear hand after" "branch hand gone" "none hand after" "none other after" "none later before"; do F+=("folder.py $f"); done
[ $1 = c27 ] || F+=("folder.py clear other idle trim" "folder.py clear other idle kill" "folder.py none other after trim" "folder.py resumehand other idle trim")
for o in cut cutsecond cutother cutresume "cut dead" "cutsecond dead" "cutother dead" "cutresume dead" "plain alive" backtwice "backtwice alive"; do O+=("own_rows.py $o"); done
./pairs.sh $1 "${F[@]}"; H_OLDER=d86 ./pairs.sh $1 "folder.py clear other idle" "folder.py none other after"; [ $1 = c27 ] || ./pairs.sh $1 "${O[@]}"
echo "======"; python3 worse.py $1
