#!/bin/bash
# ns.sh <command>: runs it with a roots/hidden-rule and processes of its own (batch.sh gives COV_ROOTS), so
# the same stored state can be looked at several times at once. All it started ends with it.
R=/home/user/rev/roots/hidden-rule; mkdir -p $R "$COV_ROOTS"
exec unshare -m -p -f --kill-child --mount-proc bash -c 'mount --bind "$COV_ROOTS" '$R'; "$@"; exit $?' _ "$@"
