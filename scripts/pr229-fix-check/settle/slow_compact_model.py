"""cody_model.py, which takes its time (argv 4, seconds) over a compaction, and can also end a response with a
context that is nearly full (a script line `FULL`), so that Codex compacts by itself."""
import os, sys, time
where = os.environ.get('CODY', '/home/user/rev/cody')
source = open(where + '/cody_model.py').read().split("\nServer(('127.0.0.1'")[0]
slow = float((sys.argv[4:] or [0])[0])
exec(compile(source, 'cody_model.py', 'exec'))
theirs = Model.responses_api
def responses_api(self, body, what, n):
    if 'CHECKPOINT COMPACTION' in str(body.get('input')) [-6000:]: time.sleep(slow); body = dict(body, input=[{'type': 'message', 'role': 'user', 'content': [{'type': 'input_text', 'text': 'SAY a summary'}]}])
    return theirs(self, body, what, n)
Model.responses_api = responses_api
Server(('127.0.0.1', port), Model).serve_forever()
