#!/bin/bash
# setup.sh FOLDER VERSION=REF... : a checkout and release build of each version
# in FOLDER/bin/VERSION. Later versions reuse what the first compiled.
# CRATES="claudemon hub-rs tui native" (the default) picks what to build.
set -e
F=$(realpath -m "$1"); shift
R=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$F/bin" "$F/tgt"
for pair in "$@"; do
  v=${pair%%=*}; ref=${pair#*=}
  if [ -d "$F/$v" ]; then git -C "$F/$v" checkout -q --detach "$ref"; else git -C "$R" worktree add --detach "$F/$v" "$ref"; fi
  mkdir -p "$F/bin/$v"
  [ -x "$F/bin/wks-shim" ] || { (cd "$F/$v/crates/workspacer-shim" && CARGO_TARGET_DIR="$F/tgt/shim" cargo build -q --release --locked --bins); cp "$F/tgt/shim/release/wks-shim" "$F/bin/"; }
  for c in ${CRATES:-claudemon hub-rs tui native}; do
    case $c in claudemon|hub-rs) d=services/$c;; *) d=apps/$c;; esac
    (cd "$F/$v/$d" && CARGO_TARGET_DIR="$F/tgt/$c" cargo build --release --locked --bins > "$F/bin/$v/$c.log" 2>&1) || { echo "$v $c FAILED"; tail -20 "$F/bin/$v/$c.log"; exit 1; }
    find "$F/tgt/$c/release" -maxdepth 1 -type f -executable -exec cp {} "$F/bin/$v/" \;
    echo "$v $c built"
  done
done
