#!/usr/bin/env python3
"""fake_model.py that also writes the brief when it is asked for one: the
hand-off prompt quotes the chat, whose TOOL lines would steer it otherwise."""
import os, re, sys
source = open(os.path.dirname(os.path.abspath(__file__)) + '/fake_model.py').read()
start = 'Server((' + "'127.0.0.1', port), Model).serve_forever()"
find = "next((n for n in have if n.endswith(suffix)), None)"
assert start in source and find in source
source = source.replace(find, "next((n for n in have if n == suffix), None) or " + find)  # `write`, not `todowrite`
exec(compile(source.replace(start, ''), 'fake_model.py', 'exec'))
BRIEF = '## Goal\nmodel-wrote-this\n## State of the work\nDone and verified: the first two requests of the user. Nothing is in progress.\n## Exact next step\nAsk the user what is next.\n'
plain = decide


def decide(body, path):
    history = turns(body, path)
    asked = [t for r, t in history if r == 'user']
    last = asked[-1] if asked else ''
    if 'You are writing a handoff brief' in last: return dict(text=BRIEF, slow=0, think='')
    m = re.search(r"write a handoff brief to (\S+)", last)
    # The agent writes it itself: once, then says so.
    if m:
        at = max(i for i, (r, _) in enumerate(history) if r == 'user')
        if any(r == 'result' for r, _ in history[at:]): return dict(text='Handoff brief written.', slow=0, think='')
        have = tools(body); name = next((n for want in SHELL for n in have if n.lower() == want), None)
        if name:
            key = 'cmd' if 'cmd' in have[name].get('properties', {}) else 'command'
            given = {key: "echo 'agent-wrote-this' > " + m.group(1)}
            if 'description' in have[name].get('properties', {}): given['description'] = 'Writes the brief'
            return dict(tool=name, args=given, slow=0, think='', space=have[name].get('_namespace'))
    return plain(body, path)


exec(start)
