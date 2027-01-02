# Measuring chat search

[REPORT.md](REPORT.md) has the results.

Tools for the review of chat search (speed, size, going back a version). They live
on the review branch only. Nothing here starts the signed-in `claude`.

```sh
apt-get install -y libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libwayland-dev libssl-dev libasound2-dev libvulkan1 mesa-vulkan-drivers xvfb xauth xdotool sqlite3 clang mold
F=/some/folder
./setup.sh $F before=origin/main search=origin/<branch>   # ~6 min per crate the first time
export WKS_SHIM=$F/bin/wks-shim AGENTS_PY=$F/search/services/claudemon/tests/support/agents.py

python3 bench.py $F/bin/before/claudemon $F/big init        # empty databases
python3 gen.py saved $F/big                                 # 2,000 chats, 1.46 GB, all 7 kinds of agent
python3 bench.py $F/bin/before/claudemon $F/files init
python3 gen.py files $F/files                               # the same, not yet imported
```

Copy a folder before each run: an engine changes it. `bench.py` measures (index,
search, load), `faults.py` breaks things on a copy of its own (kill, back, full,
locked, damaged). Start "before" from a version with saved chats (#229): main
without it knows only some providers' chats. If only a search build is at hand,
drop its triggers and `search_*` tables from the empty chats.db before `gen.py`.

`load` compares versions: run it with both, `--no-search` too, for the cost of
each new message (`cpu_ms_per_item`, `kb_per_item`).

`deletes.py` looks for bytes of deleted chats, `odd.py` takes single pieces of the
index away, `upgrade.py` times the first start after an update, `hub.py` searches
through a hub, and `sqlite_gap.py` checks SQLite by itself.
`rebuild.py` damages the index for good and watches `chats.db` being written anew
(time, kill, full disk).
`fulldisk.py` does the same without room, with SQLite's temporary file on the same disk
or another.
`statedb.py` watches `state.db` being written anew after an older version, and `memgrow.py`
whether memory keeps growing.
