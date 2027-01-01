#!/bin/bash
# run3.sh: the second lane of round 3, one after the other
cd /tmp/claude-0/s/685939380405/scratchpad/out3/providers; export LIMIT=1500
SEED=31 ./run.sh idx-d prov_index.py 30 codex codex:pty codex claude:pty
SEED=32 BIG=1 ./run.sh idx-big2 prov_index.py 26 codex codex claude:pty
SEED=2 ./run.sh look16b prov_look.py 16
SEED=1 BINV=head TAG=h ENG=x ./run.sh look16-head prov_look.py 16
SEED=33 ./run.sh idx-e prov_index.py 24 claude claude claude:pty opencode
ENGINE=1 SEED=5 LIMIT=420 ./run.sh storm-r3 prov_storm.py 60 24
SEED=6 LIMIT=420 ./run.sh storm-r3b prov_storm.py 50 20
