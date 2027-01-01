"""agents_model.py with two more words in a message: `PAR [[tool suffix, args], ...]`
calls them all in one answer, `FAIL <status>` answers the request with that error."""
import os
at = os.path.dirname(os.path.abspath(__file__))
source = open(at + '/fake_model.py').read().split("\nServer(('127.0.0.1'")[0]
source = source.replace("if 'tool' in what: blocks.append({'type': 'tool_use', 'id': 'toolu_%08d' % n, 'name': what['tool'], 'input': what['args']})",
    "if 'par' in what: blocks += [{'type': 'tool_use', 'id': 'toolu_%08d_%d' % (n, i), 'name': t, 'input': a} for i, (t, a) in enumerate(what['par'])]\n        elif 'tool' in what: blocks.append({'type': 'tool_use', 'id': 'toolu_%08d' % n, 'name': what['tool'], 'input': what['args']})")
source = source.replace("stop = 'tool_use' if 'tool' in what else 'end_turn'", "stop = 'tool_use' if 'tool' in what or 'par' in what else 'end_turn'")
source = source.replace("        if 'tool' in what:\n            item = {'type': 'function_call'",
    "        if 'par' in what:\n            output += [{'type': 'function_call', 'id': 'fc_%08d_%d' % (n, i), 'call_id': 'call_%08d_%d' % (n, i), 'name': t, 'arguments': json.dumps(a), 'status': 'completed'} for i, (t, a) in enumerate(what['par'])]\n        elif 'tool' in what:\n            item = {'type': 'function_call'")
source = source.replace("        try:\n            if 'contents' in body:", "        if what.get('fail'): return self.send({'type': 'error', 'error': {'type': 'invalid_request_error', 'message': 'fake refusal %s' % what['fail']}}, what['fail'])\n        try:\n            if 'contents' in body:")
exec(compile(source, 'fake_model.py', 'exec'))
plain = decide


def decide(body, path):
    history, have = turns(body, path), tools(body)
    at = max((i for i, (role, text) in enumerate(history) if role == 'user' and re.search(r'^\s*(?:TOOL|CALL|SAY|SLOW|THINK|PAR|FAIL) ', text, re.M)), default=None)
    asked = history[at][1] if at is not None else ''
    par, fail = re.search(r'^PAR (.*)$', asked, re.M), re.search(r'^FAIL (\d+)\s*\Z', asked, re.M)
    if fail: return dict(text='', slow=0, think='', fail=int(fail[1]))
    if par and not any(r == 'result' for r, _ in history[at:]):
        return dict(text='', slow=0, think='', par=[(next(n for n in have if n.endswith(t)), a) for t, a in json.loads(par[1])])
    return plain(body, path)


Server(('127.0.0.1', port), Model).serve_forever()
