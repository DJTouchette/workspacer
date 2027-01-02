#!/usr/bin/env python3
"""Which tags of the user's does Claude's terminal change, and is such a message doubled after a kill -9?   H_NEXT=e4 marks_tags.py"""
from marks import *
TAGS = ['pasted_content', 'pasted_content id="1"', 'system-reminder', 'task-notification', 'command-name', 'bash-input', 'user-prompt-submit-hook', 'local-command-stdout', 'ide_opened_file', 'tool_use_error', 'persisted-output', 'agent-message', 'div', 'b']
b = NEXT; f = F('marks-tags-' + b, 'f2'); rig = f.rig; env = rig.env; rig.env = lambda: dict(env(), WORKSPACER_AGENT_SHIM='detach')
try:
    use(b); rig.start(); s = begin(f, 'ta', 'pty', False)
    for how in ('a', 'b'):
        for t in TAGS: say(s, text=lambda w: '\n'.join(['ask-' + w, 'mine: <%s>x</%s>' % (t, t), 'SAY said-' + w]))
        got = {w: x for l in open(rig.row(s.id)['transcript_path']) for r in [json.loads(l)] if r.get('type') == 'user' for x in [str((r.get('message') or {}).get('content'))] for w in words('user', x)}
        if how == 'a': print('  changed by Claude:', [t for t, w in zip(TAGS, [w for w in s.chat[2:] if w.startswith('ask')]) if 'mine: <%s>x</%s>' % (t, t) not in got.get(w, '')]); print('  e.g.', [x for x in got.values() if '\\' in x][:3])
        rig.restart(); time.sleep(8); ws = [w for k, x, _ in item_list(rig, s.id) for w in words(k, x)]; print('  kill -9 (%s): twice' % how, sorted({w for w in ws if ws.count(w) > 1}), 'gone', [w for w in s.chat if w not in ws])
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
