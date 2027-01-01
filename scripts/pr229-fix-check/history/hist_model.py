"""cody_model.py with some more: BIG <n> the response says it used n tokens (Codex compacts by itself then), FAIL <n> is
an HTTP error, `\\n` in a SAY is a new line, and a request to compact is answered SUMMARY-n (after <log>.slow seconds).
fake_model.py for the Responses API, with a script a message follows line by line:
  TOOL <cmd> | CALL <tool> <json>   a call; '+TOOL'/'+CALL' goes in the same response as the one before
  SAY <text>   a message (several a turn, also before a call)    THINK <text>  a reasoning item
  WAIT <s>     nothing for so long                                SLOW <s>      the next SAY takes that long
A response ends with a call (or a group of '+' calls) or the script's end.
argv 3: `same` = every call is call_0; `turn` = counted from call_0 in every turn; else unique."""
import os, sys
where = os.environ.get('COV_SCRIPTS', '/home/user/rev/cov/scripts/chat-coverage')
source = open(where + '/fake_model.py').read().split("\nServer(('127.0.0.1'")[0]
exec(compile(source, 'fake_model.py', 'exec'))
ids = (sys.argv[3:] or ['unique'])[0]
WORD = r'^\s*(\+?TOOL|\+?CALL|SAY|THINK|WAIT|SLOW|BIG|FAIL) (.*)$'
base_send = Model.responses_api
given = {}


def script(body):
    history, have = turns(body, ''), tools(body)
    # The objective of a goal comes as an output.
    history = [('user', json.loads(x)) if r == 'result' and re.match(r'"Q\d+ ', x) else (r, x) for r, x in history]
    at = max((i for i, (role, text) in enumerate(history) if role == 'user' and re.search(WORD, text, re.M)), default=None)
    users = [i for i, (role, _) in enumerate(history) if role == 'user']
    if at is None: return [('SAY', 'echo: ' + (history[users[-1]][1][:200] if users else ''))], have, 0
    lines = re.findall(WORD, history[at][1], re.M)
    if history[users[-1]][1].lstrip().startswith('You are performing a CONTEXT CHECKPOINT'):
        try: time.sleep(float(open(log + '.slow').read()))
        except OSError: pass
        return [('SAY', 'SUMMARY-%d' % next(serial))], have, 0
    done = sum(role == 'result' for role, _ in history[at:])
    # Compacted in the turn: what it has done is not in the request any more.
    if any('SUMMARY-' in x for r, x in history[at + 1:] if r == 'user') and not done or done < given.get(history[at][1], 0) and any('SUMMARY-' in x for _, x in history): done = given.get(history[at][1], 0)
    steps, calls, skip = [], 0, done
    for k, v in lines:
        if skip:
            if k.endswith(('TOOL', 'CALL')): skip -= 1
            continue
        if calls and not k.startswith('+'): break
        steps.append((k.lstrip('+'), v)); calls += k.endswith(('TOOL', 'CALL'))
    said = any(role == 'assistant' and t for role, t in history[max([at] + [i for i, (r, _) in enumerate(history) if r == 'result']):])
    if said or not any(k in ('SAY', 'TOOL', 'CALL', 'FAIL') for k, _ in steps): steps = [('SAY', 'heard: ' + history[users[-1]][1][:200])]
    given[history[at][1]] = done + sum(k in ('TOOL', 'CALL') for k, _ in steps)
    return steps, have, done


def responses_api(self, body, what, n):
    steps, have, done = script(body)
    usage = {'input_tokens': 100 + n, 'input_tokens_details': {'cached_tokens': 0}, 'output_tokens': 20, 'output_tokens_details': {'reasoning_tokens': 0}, 'total_tokens': 120 + n}
    for k, v in steps:
        if k == 'FAIL': return self.send({'error': {'type': 'invalid_request_error', 'message': 'fake refusal ' + v}}, int(v))
        if k == 'BIG': usage.update(input_tokens=int(v), total_tokens=int(v) + 20)
    if not body.get('stream'): return base_send(self, body, what, n)
    self.begin(); seq = itertools.count(); output, slow = [], 0
    ev = lambda kind, **more: self.event(dict(type=kind, sequence_number=next(seq), **more), kind)
    whole = {'id': 'resp_%08d' % n, 'object': 'response', 'created_at': int(time.time()), 'status': 'completed', 'model': body.get('model')}
    ev('response.created', response=dict(whole, status='in_progress', output=[], usage=None))
    for k, v in steps:
        i = len(output)
        if k == 'WAIT': time.sleep(float(v)); continue
        if k == 'BIG': continue
        if k == 'SAY': v = v.replace('\\n', '\n')
        if k == 'SLOW': slow = float(v); continue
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
            for w in self.words(dict(text=v, slow=slow)): ev('response.output_text.delta', item_id=item['id'], output_index=i, content_index=0, delta=w)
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
