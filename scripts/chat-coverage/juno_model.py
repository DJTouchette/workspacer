#!/usr/bin/env python3
"""fake_model.py that also answers the hub's own prompts for Juno in the form
they ask for: a lineage summary, a recap, a reset's JSON, a reader's answer."""
import os, sys
here = os.path.dirname(os.path.abspath(__file__))
exec(open(here + '/fake_model.py').read().rsplit("Server(('127.0.0.1'", 1)[0])
told, hub_calls, every_tool = decide, itertools.count(1), tools


def tools(body):
    """Shortest name first: `CALL write` is not `todowrite`."""
    return dict(sorted(every_tool(body).items(), key=lambda t: len(t[0])))


def decide(body, path):
    asked = '\n'.join(t for r, t in turns(body, path) if r == 'user')
    for mark, answer in (('is about to be reset. Answer with one JSON object', '{"recap": "wrap-up-recap-%d", "notes": [{"kind": "promise", "key": "p", "text": "noted-promise"}]}'),
                         ('Keep a running recap', 'running-recap-%d'), ('Summarise this lineage', 'lineage-summary-%d'), ('BEGIN RECORD ', 'reader-answer-%d')):
        if mark in asked: return dict(text=answer % next(hub_calls) if '%d' in answer else answer, slow=0, think='')
    return told(body, path)


if __name__ == '__main__': Server(('127.0.0.1', port), Model).serve_forever()
