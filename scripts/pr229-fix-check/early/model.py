"""pr3_more_model.py with more words in a message, and rules for a compaction.
  WAIT <s>             nothing for so long, then the answer (a model silent before its first word)
  RETRY <status> <n>   its first n requests get that error
  ENDFAIL <status>     the answer behind the tool calls is that error, each time it is asked for (behind WAIT <s>)
  USED <n>             the answer says that n input tokens were used (makes Claude compact by itself)
  BIG <kB>             the answer is that big
  SLOW <s> with PIECES <n>   an answer of n words over so many seconds
<log>.note: seconds before the answer to a task's notification, "said-note".
<log>.compact (json, read at each compaction): {"wait": s, "fail": status, "times": n, "summary": text}."""
import os, json, time
at = '/home/user/rev/cov/scripts/chat-coverage'
source = open(at + '/pr3_more_model.py').read().split("\nServer(('127.0.0.1'")[0].replace('os.path.dirname(os.path.abspath(__file__))', repr(at))
source = source.replace("exec(compile(source, 'fake_model.py', 'exec'))", '''a = "        raw = self.rfile.read(int(self.headers.get('Content-Length') or 0))"
source = source.replace("        try:\\n            if 'contents' in body:", "        if what.get('wait'): time.sleep(what['wait'])\\n        try:\\n            if 'contents' in body:", 1)
source = source.replace("usage = {'input_tokens': 100 + n, 'output_tokens': 20, 'cache", "usage = {'input_tokens': what.get('used') or 100 + n, 'output_tokens': 20, 'cache")
exec(compile(source, 'fake_model.py', 'exec'))''')
exec(compile(source, 'pr3_more_model.py', 'exec'))
before = decide; seen = {}; compactions = [0]


def is_compaction(history): return bool(history) and 'create a detailed summary' in history[-1][1]


def decide(body, path):
    history = turns(body, path)
    if is_compaction(history):
        try: rule = json.load(open(log + '.compact'))
        except OSError: rule = {}
        compactions[0] += 1; rule.setdefault('times', 10 ** 6); what = dict(text='<summary>%s</summary>' % rule.get('summary', 'the summary'), slow=0, think='', compaction=True)
        if rule.get('wait'): what['wait'] = rule['wait']
        if rule.get('slow'): what.update(slow=rule['slow'], text='<summary>' + ' '.join('sum%d' % i for i in range(40)) + '</summary>')
        if rule.get('fail') and rule['times'] > 0: what['fail'] = rule['fail']; json.dump(dict(rule, times=rule['times'] - 1), open(log + '.compact', 'w'))
        return what
    i = max((i for i, (role, text) in enumerate(history) if role == 'user' and re.search(r'^\s*(?:TOOL|CALL|SAY|SLOW|PAR|FAIL) ', text, re.M)), default=None)
    asked = history[i][1] if i is not None else ''; what = before(body, path); word = lambda w: re.search(r'^%s (.*)$' % w, asked, re.M)
    if history and history[-1][0] == 'user' and '<task-notification>' in history[-1][1] and os.path.exists(log + '.note') and body.get('tools'):
        return dict(text='said-note', slow=0, think='', wait=float(open(log + '.note').read()))
    if not body.get('tools'): return dict(what, text=what.get('text') or 'x')              # a title, a helper's question
    key = word('SAY') and word('SAY')[1]; after = sum(r == 'result' for r, _ in history[i or 0:])
    if word('RETRY'):
        status, n = word('RETRY')[1].split(); seen[key, after] = seen.get((key, after), 0) + 1
        if seen[key, after] <= int(n): return dict(what, fail=int(status))
    if word('WAIT') and not what.get('tool'): what['wait'] = float(re.match(r'[\d.]*', word('WAIT')[1])[0] or 0)
    if word('USED') and (not after or what.get('text')): what['used'] = int(word('USED')[1]) if not after else 200
    if word('ENDFAIL') and what.get('text'): what['fail'] = int(word('ENDFAIL')[1])
    if word('BIG') and what.get('text'): what['text'] += ' ' + 'b' * 1000 * int(word('BIG')[1])
    if word('PIECES') and what.get('text'): what['text'] = ' '.join('p%d' % k for k in range(int(word('PIECES')[1]))) + ' ' + what['text']
    return what



def kind(value):
    """Of a key only this: none, a made-up one (Claude's, or the "x" of OpenCode), or another. Its value is never kept."""
    return 'none' if value is None else 'made-up' if value.split()[-1:] in (['sk-ant-fake'], ['x']) else 'OTHER'
post = Model.do_POST
def do_POST(self):
    with lock, open(log + '.keys', 'a') as f: f.write('x-api-key %s, authorization %s\n' % (kind(self.headers.get('x-api-key')), kind(self.headers.get('authorization'))))
    post(self)
Model.do_POST = do_POST


Server(('127.0.0.1', port), Model).serve_forever()
