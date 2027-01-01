#!/usr/bin/env python3
"""fake_model.py (Chat Completions) with turns that go wrong. More lines a prompt can have:

  STOP <reason>       the text ends with that finish_reason (length, content_filter)
  STOPCALL <reason>   the tool call does, with its arguments cut off
  FAIL <status> [n]   the request is refused with that status, every time or n times
  LATE <seconds>      nothing comes for so long (after a tool: with LATER)
"""
import os, sys, threading, time, re
here = os.path.dirname(os.path.abspath(__file__))
text = open(here + '/fake_model.py').read()
text = text.replace("    def chat(self, body, what, n):\n", '''    def chat(self, body, what, n):
        said = '\\n'.join(t for r, t in turns(body, self.path) if r == 'user')
        last = [t for r, t in turns(body, self.path) if r == 'user'][-1:] or ['']
        get = lambda word: (re.findall(r'^\\s*%s (.*)$' % word, last[0], re.M) or [None])[0]
        results = turns(body, self.path)[-1][0] == 'result'
        fail, stop_as, cut = get('FAIL'), get('STOP'), get('STOPCALL')
        if fail and not results:
            status, _, times = fail.partition(' ')
            with lock: FAILED[last[0]] = FAILED.get(last[0], 0) + 1
            if not times or FAILED[last[0]] <= int(times):
                return self.send({'error': {'message': 'made-to-fail', 'type': 'x', 'code': 'x'}}, int(status))
        time.sleep(float((get('LATER') if results else get('LATE')) or 0))
''').replace("        stop = 'tool_calls' if call else 'stop'\n        if not body", '''        stop = (cut or 'tool_calls') if call else (stop_as or 'stop')
        if call and cut: call[0]['function']['arguments'] = call[0]['function']['arguments'][:12]
        if not body''').replace("serial, lock =", "FAILED = {}\nserial, lock =")
assert 'made-to-fail' in text and 'cut or' in text and 'FAILED = {}' in text
exec(compile(text, 'fake_model+review', 'exec'))
