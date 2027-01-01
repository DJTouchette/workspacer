#!/bin/bash
# walks.sh <first seed> <last> <jobs> <logdir> [steps]: walk3.py (WALKER) on COV_BIN, turn about stream, pty and mixed, without an old version, with c27, with d86.
W=$(dirname "$(readlink -f "$0")"); T=(stream pty mixed); O=(none c27 none d86)
for i in $(seq $1 $2); do echo "w$i-${T[i%3]}-${O[i%4]}|python3 $W/${WALKER:-walk3.py} $i ${5:-22} ${T[i%3]} ${O[i%4]} $WALK"; done | T=600 /home/user/rev/batch.sh $3 $4
