#!/bin/bash
cd /tmp/claude-0/s/685939380405/scratchpad/out3/providers; export TAG=r4a
for h in noperm dir noperm; do HOW=$h LIMIT=200 ./run.sh r4/childfail-$h$((++n)) prov_childfail.py; done
SEED=2 LIMIT=290 ./run.sh r4/look16a prov_look.py 16
SEED=5 LIMIT=290 ./run.sh r4/look16b prov_look.py 16
SEED=44 BIG=1 LIMIT=900 ./run.sh r4/idx-big prov_index.py 14 codex claude claude:pty
