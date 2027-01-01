#!/usr/bin/env python3
"""deletes.py's `reader` case, reading the files instead of mapping them (a log that is emptied meanwhile ends a mapped read).   reader_case.py ENGINE HOME"""
import os, sys, deletes
def left(home, marks):
    out = {}
    for folder, _, names in os.walk(home + '/data'):
        for name in names:
            m = open(os.path.join(folder, name), 'rb').read()
            for mark, kind in marks.items():
                if mark in m: out[name + ': ' + kind] = out.get(name + ': ' + kind, 0) + 1
    return out
deletes.left = left
engine, home = sys.argv[1:]; sys.argv = ['x', engine, engine, home, 'reader']; deletes.main()
