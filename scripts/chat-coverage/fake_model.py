#!/usr/bin/env python3
"""A language model that does as it is told, for the real agent CLIs.

Speaks Anthropic Messages, OpenAI Chat Completions, OpenAI Responses and Gemini
generateContent, streamed and not. The last user message steers it, one
instruction a line, anywhere in the text:

  TOOL <shell command>        calls the agent's shell tool, then answers
  CALL <tool suffix> <json>   calls the first tool whose name ends so
  SLOW <seconds>              the answer takes that long
  SAY <text>                  the answer is that text
  THINK <text>                reasons that first (Anthropic, Responses)

Several TOOL/CALL lines run one after the other. Without SAY the answer is
`echo: ` and the start of the message. Every request is appended to the log
file (argv 2) as one JSON line, so a test can see what reached a model.
"""
import http.server, itertools, json, re, sys, threading, time

port, log = int(sys.argv[1]), sys.argv[2]
serial, lock = itertools.count(1), threading.Lock()
SHELL = ('bash', 'shell', 'exec_command', 'run_shell_command', 'shell_command', 'local_shell')


def text_of(content):
    if isinstance(content, str):
        return content
    if isinstance(content, dict):
        content = [content]
    return '\n'.join(p.get('text') or '' for p in content or [] if isinstance(p, dict))


def turns(body, path):
    """[(role, text)] with role user, assistant, call or result."""
    out = []
    if 'contents' in body:
        for m in body['contents']:
            for p in m.get('parts', []):
                if 'functionCall' in p: out.append(('call', ''))
                elif 'functionResponse' in p: out.append(('result', json.dumps(p['functionResponse'])))
                elif p.get('text'): out.append((('assistant' if m.get('role') == 'model' else 'user'), p['text']))
    elif 'input' in body:
        items = body['input']
        if isinstance(items, str): items = [{'role': 'user', 'content': items}]
        for m in items:
            kind = m.get('type', 'message')
            if kind == 'message' or 'role' in m: out.append((m.get('role', 'user'), text_of(m.get('content'))))
            elif kind.endswith('_call'): out.append(('call', ''))
            elif kind.endswith('_output'): out.append(('result', json.dumps(m.get('output'))))
    else:
        for m in body.get('messages', []):
            role, content = m['role'], m.get('content')
            if role == 'tool': out.append(('result', text_of(content)))
            elif role == 'assistant':
                calls = len(m.get('tool_calls') or [])
                if isinstance(content, list): calls += sum(p.get('type') == 'tool_use' for p in content)
                out.append(('assistant', text_of(content)))
                out += [('call', '')] * calls
            elif role == 'user' and isinstance(content, list) and any(p.get('type') == 'tool_result' for p in content):
                out += [('result', text_of(p.get('content'))) for p in content if p.get('type') == 'tool_result']
                # What is steered in beside a tool's result is a user's text too.
                rest = '\n'.join(p.get('text', '') for p in content if p.get('type') == 'text')
                if re.search(r'^\s*(TOOL|CALL|SAY|SLOW) ', rest, re.M): out.append(('user', rest))
            else: out.append((role, text_of(content)))
    return out


def tools(body):
    found = {}
    def add(name, schema):
        # A name of both the CLI and an MCP server: the CLI's own is `own@<name>`.
        if name in found: found.setdefault('own@' + name, found[name])
        if name: found[name] = schema or {}
    for t in body.get('tools') or []:
        if 'functionDeclarations' in t:
            for f in t['functionDeclarations']: add(f['name'], f.get('parameters') or f.get('parametersJsonSchema'))
        elif t.get('type') == 'namespace':
            for f in t.get('tools', []): add(f['name'], dict(f.get('parameters') or {}, _namespace=t['name']))
        elif 'function' in t: add(t['function']['name'], t['function'].get('parameters'))
        else: add(t.get('name') or t.get('type'), t.get('input_schema') or t.get('parameters'))
    return found


def decide(body, path):
    history, have = turns(body, path), tools(body)
    at = max((i for i, (role, text) in enumerate(history)
              if role == 'user' and re.search(r'^\s*(?:TOOL|CALL|SAY|SLOW|THINK) ', text, re.M)), default=None)
    last = max((i for i, (role, _) in enumerate(history) if role == 'user'), default=None)
    if at is None or (last is not None and last > at and any(r == 'assistant' and t for r, t in history[at:last])):
        at = last
    asked = history[at][1] if at is not None else ''
    lines = re.findall(r'^\s*(TOOL|CALL|SLOW|SAY|THINK) (.*)$', asked, re.M)
    done = sum(role == 'result' for role, _ in history[(at if at is not None else 0):])
    calls = [(k, v) for k, v in lines if k in ('TOOL', 'CALL')]
    slow = sum(float(v) for k, v in lines if k == 'SLOW')
    think = '\n'.join(v for k, v in lines if k == 'THINK')
    if done < len(calls):
        kind, value = calls[done]
        if kind == 'TOOL':
            name = next((n for want in SHELL for n in have if n.lower() == want), None)
            if name:
                fields = have[name].get('properties', {})
                key = 'cmd' if 'cmd' in fields else 'command'
                arg = ['bash', '-lc', value] if fields.get(key, {}).get('type') == 'array' else value
                given = {key: arg}
                if 'description' in fields: given['description'] = 'Runs what was asked'
                return dict(tool=name, args=given, slow=0, think=think, space=have[name].get('_namespace'))
        else:
            suffix, _, given = value.partition(' ')
            name = next((n for n in have if n.endswith(suffix)), None)
            if name:
                return dict(tool=name.split('@')[-1], args=json.loads(given or '{}'), slow=0, think=think, space=have[name].get('_namespace'))
        return dict(text='no tool for: %s (have %s)' % (value, ' '.join(have)[:600]), slow=0, think='')
    say = '\n'.join(v for k, v in lines if k == 'SAY')
    if not say:
        results = [t for r, t in history[(at if at is not None else 0):] if r == 'result']
        say = ('tool said: ' + results[-1][:1500]) if results else 'echo: ' + asked.strip()[:400]
    return dict(text=say, slow=slow, think=think)


class Model(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *a): pass

    def send(self, value, status=200):
        data = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def begin(self):
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Connection', 'close')
        self.end_headers()
        self.close_connection = True

    def event(self, value, name=None):
        self.wfile.write(((('event: %s\n' % name) if name else '') + 'data: %s\n\n' % (value if isinstance(value, str) else json.dumps(value))).encode())
        self.wfile.flush()

    def do_HEAD(self):
        self.send_response(200); self.send_header('Content-Length', '0'); self.end_headers()

    def do_GET(self):
        if 'models' in self.path:
            return self.send({'object': 'list', 'data': [{'id': 'fake-model', 'object': 'model', 'created': 1, 'owned_by': 'test'}], 'models': []})
        self.send({})

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get('Content-Length') or 0))
        if self.headers.get('Content-Encoding'):
            return self.send({'error': 'compressed'}, 415)
        try: body = json.loads(raw or b'{}')
        except ValueError: return self.send({}, 400)
        if 'count_tokens' in self.path or 'countTokens' in self.path:
            return self.send({'input_tokens': 10, 'totalTokens': 10})
        if not any(k in body for k in ('messages', 'input', 'contents')):
            return self.send({})
        what, n = decide(body, self.path), next(serial)
        with lock, open(log, 'a') as f:
            f.write(json.dumps({'n': n, 't': time.time(), 'path': self.path, 'model': body.get('model'), 'answer': what,
                                'system': (text_of(body.get('system')) if 'system' in body else body.get('instructions') or '')[:20000],
                                'tools': list(tools(body)), 'turns': turns(body, self.path)}) + '\n')
        try:
            if 'contents' in body: self.gemini(body, what, n)
            elif 'input' in body: self.responses_api(body, what, n)
            elif 'chat/completions' in self.path: self.chat(body, what, n)
            else: self.anthropic(body, what, n)
        except (BrokenPipeError, ConnectionResetError): pass

    def words(self, what):
        parts = re.findall(r'\s*\S+\s*', what['text']) or [what['text'] or '.']
        parts = [''.join(parts[i::1][:1]) for i in range(len(parts))]
        if len(parts) > 200: parts = [what['text'][i:i + 200] for i in range(0, len(what['text']), 200)]
        for p in parts:
            yield p
            time.sleep(what['slow'] / len(parts) if what['slow'] else 0.002)

    def anthropic(self, body, what, n):
        usage = {'input_tokens': 100 + n, 'output_tokens': 20, 'cache_creation_input_tokens': 0, 'cache_read_input_tokens': 0}
        blocks = []
        if what.get('think') and body.get('thinking', {}).get('type') not in (None, 'disabled'):
            blocks.append({'type': 'thinking', 'thinking': what['think'], 'signature': 'c2ln'})
        if 'tool' in what: blocks.append({'type': 'tool_use', 'id': 'toolu_%08d' % n, 'name': what['tool'], 'input': what['args']})
        else: blocks.append({'type': 'text', 'text': what['text']})
        stop = 'tool_use' if 'tool' in what else 'end_turn'
        message = {'id': 'msg_%08d' % n, 'type': 'message', 'role': 'assistant', 'model': body.get('model'), 'stop_sequence': None, 'usage': usage}
        if not body.get('stream'):
            return self.send(dict(message, content=blocks, stop_reason=stop))
        self.begin()
        self.event({'type': 'message_start', 'message': dict(message, content=[], stop_reason=None)}, 'message_start')
        for i, b in enumerate(blocks):
            empty = dict(b, **({'text': ''} if b['type'] == 'text' else {'input': {}} if b['type'] == 'tool_use' else {'thinking': '', 'signature': ''}))
            self.event({'type': 'content_block_start', 'index': i, 'content_block': empty}, 'content_block_start')
            delta = lambda d: self.event({'type': 'content_block_delta', 'index': i, 'delta': d}, 'content_block_delta')
            if b['type'] == 'text':
                for w in self.words(what): delta({'type': 'text_delta', 'text': w})
            elif b['type'] == 'tool_use': delta({'type': 'input_json_delta', 'partial_json': json.dumps(b['input'])})
            else:
                delta({'type': 'thinking_delta', 'thinking': b['thinking']}); delta({'type': 'signature_delta', 'signature': b['signature']})
            self.event({'type': 'content_block_stop', 'index': i}, 'content_block_stop')
        self.event({'type': 'message_delta', 'delta': {'stop_reason': stop, 'stop_sequence': None}, 'usage': usage}, 'message_delta')
        self.event({'type': 'message_stop'}, 'message_stop')

    def chat(self, body, what, n):
        usage = {'prompt_tokens': 100 + n, 'completion_tokens': 20, 'total_tokens': 120 + n}
        base = {'id': 'chatcmpl-%d' % n, 'created': int(time.time()), 'model': body.get('model')}
        call = 'tool' in what and [{'index': 0, 'id': 'call_%08d' % n, 'type': 'function', 'function': {'name': what['tool'], 'arguments': json.dumps(what['args'])}}]
        stop = 'tool_calls' if call else 'stop'
        if not body.get('stream'):
            m = {'role': 'assistant', 'content': what.get('text')}
            if call: m['tool_calls'] = call
            return self.send(dict(base, object='chat.completion', choices=[{'index': 0, 'message': m, 'finish_reason': stop}], usage=usage))
        self.begin()
        chunk = lambda d, f=None: self.event(dict(base, object='chat.completion.chunk', choices=[{'index': 0, 'delta': d, 'finish_reason': f}]))
        chunk({'role': 'assistant', 'content': ''})
        if call: chunk({'tool_calls': call})
        else:
            for w in self.words(what): chunk({'content': w})
        chunk({}, stop)
        self.event(dict(base, object='chat.completion.chunk', choices=[], usage=usage))
        self.event('[DONE]')

    def responses_api(self, body, what, n):
        usage = {'input_tokens': 100 + n, 'input_tokens_details': {'cached_tokens': 0}, 'output_tokens': 20, 'output_tokens_details': {'reasoning_tokens': 0}, 'total_tokens': 120 + n}
        rid = 'resp_%08d' % n
        output = []
        if what.get('think'):
            output.append({'type': 'reasoning', 'id': 'rs_%08d' % n, 'summary': [{'type': 'summary_text', 'text': what['think']}], 'encrypted_content': 'x'})
        if 'tool' in what:
            item = {'type': 'function_call', 'id': 'fc_%08d' % n, 'call_id': 'call_%08d' % n, 'name': what['tool'], 'arguments': json.dumps(what['args']), 'status': 'completed'}
            if what.get('space'): item['namespace'] = what['space']
            output.append(item)
        else:
            output.append({'type': 'message', 'id': 'msg_%08d' % n, 'role': 'assistant', 'status': 'completed', 'content': [{'type': 'output_text', 'text': what['text'], 'annotations': []}]})
        whole = {'id': rid, 'object': 'response', 'created_at': int(time.time()), 'status': 'completed', 'model': body.get('model'), 'output': output, 'usage': usage}
        if not body.get('stream'): return self.send(whole)
        self.begin()
        seq = itertools.count()
        ev = lambda kind, **more: self.event(dict(type=kind, sequence_number=next(seq), **more), kind)
        ev('response.created', response=dict(whole, status='in_progress', output=[], usage=None))
        for i, item in enumerate(output):
            if item['type'] == 'message':
                ev('response.output_item.added', output_index=i, item=dict(item, status='in_progress', content=[]))
                ev('response.content_part.added', item_id=item['id'], output_index=i, content_index=0, part={'type': 'output_text', 'text': '', 'annotations': []})
                for w in self.words(what): ev('response.output_text.delta', item_id=item['id'], output_index=i, content_index=0, delta=w)
                ev('response.output_text.done', item_id=item['id'], output_index=i, content_index=0, text=what['text'])
                ev('response.content_part.done', item_id=item['id'], output_index=i, content_index=0, part=item['content'][0])
            elif item['type'] == 'reasoning':
                ev('response.output_item.added', output_index=i, item=dict(item, summary=[]))
                ev('response.reasoning_summary_part.added', item_id=item['id'], output_index=i, summary_index=0, part={'type': 'summary_text', 'text': ''})
                ev('response.reasoning_summary_text.delta', item_id=item['id'], output_index=i, summary_index=0, delta=what['think'])
                ev('response.reasoning_summary_text.done', item_id=item['id'], output_index=i, summary_index=0, text=what['think'])
            else:
                ev('response.output_item.added', output_index=i, item=dict(item, arguments='', status='in_progress'))
                ev('response.function_call_arguments.delta', item_id=item['id'], output_index=i, delta=item['arguments'])
                ev('response.function_call_arguments.done', item_id=item['id'], output_index=i, arguments=item['arguments'])
            ev('response.output_item.done', output_index=i, item=item)
        ev('response.completed', response=whole)

    def gemini(self, body, what, n):
        part = {'functionCall': {'id': 'g%d' % n, 'name': what['tool'], 'args': what['args']}} if 'tool' in what else {'text': what['text']}
        value = {'candidates': [{'content': {'role': 'model', 'parts': [part]}, 'finishReason': 'STOP', 'index': 0}],
                 'usageMetadata': {'promptTokenCount': 100, 'candidatesTokenCount': 20, 'totalTokenCount': 120}, 'modelVersion': 'fake'}
        if 'stream' not in self.path: return self.send(value)
        self.begin()
        self.event(value)


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True


Server(('127.0.0.1', port), Model).serve_forever()
