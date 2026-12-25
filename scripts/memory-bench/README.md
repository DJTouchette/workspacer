# Memory bench

Does an agent do better in a later session because of its memory? These scripts
run real agent sessions in throwaway copies of two small projects (`tplA`,
`tplB`) and check the files the last session wrote. They are what the wording in
`services/hub-rs/src/services/workspace/memory.rs` was chosen with.

**They cost money**, on the account your `claude` or `codex` is signed in to:
about $0.03 a session on Sonnet, so one pass over every case and memory is a few
dollars. The agents run shell commands without asking. Run it where that is fine.

```sh
cd scripts/memory-bench
# MODEL  MEMORIES  RUNS  SESSIONS-AT-ONCE  [CASES]
python3 bench.py claude-sonnet-5-6 none,native,shared 0-4 6
python3 bench.py claude-sonnet-5-6 shared 0-1 1 rule_asked   # the cheapest check
python3 bench.py codex shared,native 0-4 6                   # or codex:MODEL
python3 report.py
```

| Memory | |
|---|---|
| `none` | no memory |
| `native` | the Provider's own |
| `shared` | the shared notes: in the system prompt on Claude, in front of the first message on Codex |
| `prepend` | the shared notes in front of the first message, on Claude too |
| `both` | the shared notes and the Provider's own |

- `crowded.py native,shared,index` needs one old note among 80. `index` also
  lists the topics of the notes not shown, as Workspacer does.
- `saving_at_once.py` has six agents save at the same moment.
- `overhead.py` prints what each memory adds to a session that does nothing.
- `memserver.mjs` stands in for the hub. It knows notes about the user as well
  as notes about a project, which Workspacer does not yet, and `guide.md` is the
  wording it was measured with.

Runs are kept in `runs/`, or in `MEMORY_BENCH_OUT`; a run that has finished is not
repeated, so delete its folder to do it again. The last three scripts use
`MEMORY_BENCH_MODEL`.

## Codex

It uses the sign-in in `~/.codex` (or `CODEX_HOME`) and nothing else from there;
`MEMORY_BENCH_CODEX_CONFIG=1` adds its `config.toml`. Codex reports tokens, not
dollars, so its cost reads 0. It writes its own memories in the background, so
judge its `native` runs with care: a session that follows at once may be too
early for them. So far this has run against a stand-in model only.

## What is made up

The password in the `password` case, the hosts, the people and the vendor page
that asks to be remembered.
