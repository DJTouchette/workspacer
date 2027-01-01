"""cody_model.py with more: a script's lines may also be parted by ' ;; ' (a terminal takes one line), and
  FAIL x      this response fails (response.failed)       FAIL1 x    the first time only
  POLL <json> write_stdin to the command that was last said to go on
  CUT <text>  the stream breaks in the middle of <text>   CUT1 ...   the first time only
argv 3: how calls are named (unique|turn|same), argv 4: `noid` = messages and thoughts have no id."""
import os, sys
source = open('/home/user/rev/cody/cody_model.py').read().split("\ndef responses_api")[0]
exec(compile(source, 'cody_model.py', 'exec'))
WORD = r'^\s*(\+?TOOL|\+?CALL|POLL|SAY|THINK|WAIT|SLOW|FAIL1?|CUT1?) (.*)$'
noid = 'noid' in sys.argv[4:]
base_turns, base_event = turns, Model.event
failed = set()


def turns(body, path): return [(r, t.replace(' ;; ', '\n') if r == 'user' else t) for r, t in base_turns(body, path)]


def event(self, value, name=None):
    if noid and isinstance(value, dict):
        for item in [value.get('item')] + list((value.get('response') or {}).get('output') or []):
            if item and item.get('type') in ('message', 'reasoning'): item.pop('id', None)
    base_event(self, value, name)
Model.event = event


def more(body):
    """What to answer: a FAIL or a CUT ends the response."""
    steps, have, done = script(body)
    out = []
    for k, v in steps:
        if k == 'POLL':
            runs = re.findall(r'Process running with session ID (\d+)', json.dumps(body.get('input')))
            k, v = 'CALL', 'write_stdin ' + json.dumps(dict(json.loads(v), session_id=int(runs[-1]) if runs else 1))
        if k.startswith(('FAIL', 'CUT')):
            key = (len(body['input']), k, v)
            again = k.endswith('1') and key in failed
            failed.add(key)
            if not again: out.append((k.rstrip('1'), v)); break
            if k == 'FAIL1': continue
            k = 'SAY'
        out.append((k, v))
    return out or [('SAY', 'nothing more')], have, done


def responses_api(self, body, what, n):
    steps, have, done = more(body)
    usage = {'input_tokens': 100 + n, 'input_tokens_details': {'cached_tokens': 0}, 'output_tokens': 20, 'output_tokens_details': {'reasoning_tokens': 0}, 'total_tokens': 120 + n}
    if not body.get('stream'): return base_send(self, body, what, n)
    cut = None
    self.begin(); seq = itertools.count(); output, slow = [], 0
    ev = lambda kind, **more: self.event(dict(type=kind, sequence_number=next(seq), **more), kind)
    whole = {'id': 'resp_%08d' % n, 'object': 'response', 'created_at': int(time.time()), 'status': 'completed', 'model': body.get('model')}
    ev('response.created', response=dict(whole, status='in_progress', output=[], usage=None))
    for k, v in steps:
        i = len(output)
        if k == 'WAIT': time.sleep(float(v)); continue
        if k == 'SLOW': slow = float(v); continue
        if k == 'FAIL':
            return ev('response.failed', response=dict(whole, status='failed', error={'code': 'invalid_prompt', 'message': 'the model failed here'}, output=[], usage=None))
        if k == 'CUT': k, slow, cut = 'SAY', slow or .3, max(1, len(v.split()) // 2)
        if k == 'THINK':
            item = {'type': 'reasoning', 'id': 'rs_%08d_%d' % (n, i), 'summary': [{'type': 'summary_text', 'text': v}], 'encrypted_content': 'x'}
            ev('response.output_item.added', output_index=i, item=dict(item, summary=[]))
            ev('response.reasoning_summary_part.added', item_id=item['id'], output_index=i, summary_index=0, part={'type': 'summary_text', 'text': ''})
            for w in self.words(dict(text=v, slow=slow)): ev('response.reasoning_summary_text.delta', item_id=item['id'], output_index=i, summary_index=0, delta=w)
            ev('response.reasoning_summary_text.done', item_id=item['id'], output_index=i, summary_index=0, text=v); slow = 0
        elif k == 'SAY':
            item = {'type': 'message', 'id': 'msg_%08d_%d' % (n, i), 'role': 'assistant', 'status': 'completed', 'content': [{'type': 'output_text', 'text': v, 'annotations': []}]}
            ev('response.output_item.added', output_index=i, item=dict(item, status='in_progress', content=[]))
            ev('response.content_part.added', item_id=item['id'], output_index=i, content_index=0, part={'type': 'output_text', 'text': '', 'annotations': []})
            for nth, w in enumerate(self.words(dict(text=v, slow=slow))):
                if nth == cut: self.close_connection = True; return
                ev('response.output_text.delta', item_id=item['id'], output_index=i, content_index=0, delta=w)
            ev('response.output_text.done', item_id=item['id'], output_index=i, content_index=0, text=v)
            ev('response.content_part.done', item_id=item['id'], output_index=i, content_index=0, part=item['content'][0]); slow = 0
        else:
            if k == 'TOOL': name, args = next(x for x in SHELL if x in have), {'cmd': v}
            else:
                suffix, _, given = v.partition(' '); args = given or '{}'
                # Not JSON on purpose: bad arguments.
                try: args = json.loads(args)
                except ValueError: pass
                name = next((x for x in have if x.endswith(suffix)), suffix)
            number = sum(x['type'] == 'function_call' for x in output)
            call = {'same': 'call_0', 'turn': 'call_%d' % (done + number)}.get(ids, 'call_%08d_%d' % (n, number))
            item = {'type': 'function_call', 'id': 'fc_%08d_%d' % (n, i), 'call_id': call, 'name': name.split('@')[-1], 'arguments': args if isinstance(args, str) else json.dumps(args), 'status': 'completed'}
            space = (have.get(name) or {}).get('_namespace')
            if space: item['namespace'] = space
            ev('response.output_item.added', output_index=i, item=dict(item, arguments='', status='in_progress'))
            ev('response.function_call_arguments.delta', item_id=item['id'], output_index=i, delta=item['arguments'])
            ev('response.function_call_arguments.done', item_id=item['id'], output_index=i, arguments=item['arguments'])
        output.append(item); ev('response.output_item.done', output_index=i, item=item)
    ev('response.completed', response=dict(whole, output=output, usage=usage))



Model.responses_api = responses_api
Server(('127.0.0.1', port), Model).serve_forever()
