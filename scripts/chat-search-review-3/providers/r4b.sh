#!/bin/bash
cd /tmp/claude-0/s/685939380405/scratchpad/out3/providers; export TAG=r4b
SEED=41 LIMIT=1000 ./run.sh r4/idx-a prov_index.py 24 claude claude:pty codex codex:pty
SEED=42 LIMIT=800 ./run.sh r4/idx-b prov_index.py 16 copilot antigravity pi acp codex
