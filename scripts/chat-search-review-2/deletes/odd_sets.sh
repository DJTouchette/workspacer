#!/bin/bash
# round 1's odd.py, faults.py and deletes.py on head, each case once (log/r1_*.txt)
source /tmp/claude-0/s/685939380405/scratchpad/out/deletes/run.sh
mkdir -p $R/b; cp -r $R/files $R/b/none; 
D=$S/kit/speed
python3 $D/odd.py $H $R/mid > log/r1_odd.txt 2>&1
for f in kill full locked damaged; do python3 $D/faults.py $f $H $R/mid > log/r1_faults_$f.txt 2>&1; done
python3 $D/deletes.py $H $F $R/mid > log/r1_deletes.txt 2>&1
