"""pr3_more_model.py with one word more: `MIX [["text", "..."], ["tool", "Bash", {...}], ...]` answers with just these
blocks, in this order (text behind a call in one answer); `SLOW` is the time each text takes."""
at = '/home/user/rev/cov/scripts/chat-coverage'
source = open(at + '/pr3_more_model.py').read().split("\nServer(('127.0.0.1'")[0].replace('os.path.dirname(os.path.abspath(__file__))', repr(at))
source = source.replace("exec(compile(source, 'fake_model.py', 'exec'))", '''a = "        elif 'tool' in what: blocks.append({'type': 'tool_use', 'id': 'toolu_%08d' % n, 'name': what['tool'], 'input': what['args']})"
assert a in source and 'for w in self.words(what): delta' in source
source = source.replace(a, "        elif 'mix' in what: blocks += [{'type': 'text', 'text': b[1]} if b[0] == 'text' else {'type': 'tool_use', 'id': 'toolu_%08d_%d' % (n, i), 'name': b[1], 'input': b[2]} for i, b in enumerate(what['mix'])]\\n" + a)
source = source.replace('for w in self.words(what): delta', "for w in self.words(dict(what, text=b['text'])): delta").replace("if 'tool' in what or 'par' in what else", "if 'tool' in what or 'par' in what or any(b[0] == 'tool' for b in what.get('mix', [])) else")
exec(compile(source, 'fake_model.py', 'exec'))''')
exec(compile(source, 'pr3_more_model.py', 'exec'))
before = decide


def decide(body, path):
    history = turns(body, path); at = max((i for i, (role, text) in enumerate(history) if role == 'user' and re.search(r'^\s*(?:TOOL|CALL|SAY|SLOW|MIX|PAR|FAIL) ', text, re.M)), default=None)
    asked = history[at][1] if at is not None else ''; mix = re.search(r'^MIX (.*)$', asked, re.M); slow = re.search(r'^SLOW (.*)$', asked, re.M)
    if mix and not any(r == 'result' for r, _ in history[at:]): return dict(text='', slow=float(slow[1]) if slow else 0, think='', mix=json.loads(mix[1]))
    return before(body, path)


Server(('127.0.0.1', port), Model).serve_forever()
