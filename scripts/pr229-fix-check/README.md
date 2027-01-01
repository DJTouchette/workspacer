# Checking the fixes of PR #229

Scripts of the check after the third review round. The report is REPORT.md.

- `build.sh` builds the worktrees under `/home/user/rev` (`V="p2" bash build.sh`); `batch.sh` runs several scripts side by side.
- They need the reviewer's scripts (`../chat-coverage-round3/{cody,clara,ida}`) at `/home/user/rev/{cody,clara,ida}`, and `scripts/chat-coverage` of `claude/sweet-goodall-3t9ttc` with `rig.patch` of this folder at `/home/user/rev/cov`.
- `recheck.sh <build>` runs every finding of the report again. On `cb1d564`, without their fixes, all of them fail there at least in the app or in a terminal; P3 in a terminal, P10 and P11 do not fail in every run.
- `COV_BIN=/home/user/rev/bin/<build>` is the build under test, `COV_ROOTS` the folder for its throw-away homes.
- The first lines of each script say what it does and takes.
