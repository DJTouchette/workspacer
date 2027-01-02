#!/usr/bin/env python3
"""OpenCode, Pi, Copilot, Claude and Codex, told apart by their arguments.

Each says what its real CLI says (OpenCode 1.19, Pi 1.12, Copilot 1.0.129,
Claude 2.1.358, Codex 0.180, or 0.132 where there is a file `old`), as far as
the engine reads it. Turn n of a conversation is a text of WORDS words, a
tool call, and a second text; conversations are remembered on disk, so one that
is continued goes on counting. OpenCode and Copilot have a subagent do some of
it when a prompt says `delegate`; its words are `t<n>-ka<m>` and `t<n>-kb<m>`.
"""
import base64, datetime, glob, hashlib, http.server, json, os, queue, re, select, socket, struct, sys, threading, time, uuid

WORDS = 40
HOME = os.environ['HOME']
args = sys.argv[1:]


def option(name):
    return args[args.index(name) + 1]


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec='milliseconds').replace('+00:00', 'Z')


def ms():
    return int(time.time() * 1000)


def words(turn, part):
    """Stops half way while there is a file `mute`."""
    for n in range(1, WORDS + 1):
        while n > WORDS / 2 and os.path.exists(HOME + '/mute'):
            time.sleep(0.02)
        yield 't%d-%s%d ' % (turn, part, n)
        time.sleep(0.01)


def whole(turn, part):
    return ''.join('t%d-%s%d ' % (turn, part, n) for n in range(1, WORDS + 1))


def work():
    """Does not end while there is a file `hold`."""
    time.sleep(0.4)
    while os.path.exists(HOME + '/hold'):
        time.sleep(0.02)


def hangs():
    """Answers nothing while there is a file `hangs`."""
    while os.path.exists(HOME + '/hangs'):
        time.sleep(0.02)


def tells_events():
    try:
        return open(HOME + '/hangs').read() == 'events'
    except OSError:
        return False


def starts():
    """Takes as long as the file `starts` says, or fails."""
    if os.path.exists(HOME + '/starts'):
        with open(HOME + '/starts') as file:
            how = file.read()
        if how == 'not':
            sys.exit('out of order')
        time.sleep(float(how))


writing = threading.Lock()


def line(value):
    with writing:
        sys.stdout.write(json.dumps(value) + '\n')
        sys.stdout.flush()


def remembered(name):
    """The number of the turn that begins now in the conversation `name`."""
    os.makedirs(HOME + '/conversations', exist_ok=True)
    path = '%s/conversations/%s' % (HOME, name)
    with open(path, 'a') as file:
        file.write('x')
    return os.path.getsize(path)


def copilot():
    turn = remembered(option('--session-id'))
    os.makedirs('%s/.copilot/session-state/%s' % (HOME, option('--session-id')), exist_ok=True)
    with open(HOME + '/prompt', 'w') as file:
        file.write(option('-p'))

    def event(kind, data):
        line({'type': kind, 'data': data, 'id': str(uuid.uuid4()), 'timestamp': now()})

    def message(id, part, tools):
        event('assistant.message_start', {'messageId': id})
        for word in words(turn, part):
            event('assistant.message_delta', {'messageId': id, 'deltaContent': word})
        event('assistant.message', {'messageId': id, 'content': whole(turn, part), 'toolRequests': tools})

    def subagent(task, call):
        # Each frame of its own says whose it is.
        id = 'f00d0000-0000-4000-8000-%012d' % turn
        def event(kind, data):
            line({'type': kind, 'data': data, 'agentId': id, 'id': str(uuid.uuid4()), 'timestamp': now()})
        about = {'toolCallId': call, 'agentName': 'general-purpose', 'agentDisplayName': 'looker'}
        event('subagent.started', {**about, 'agentDescription': 'look', 'agentType': 'general-purpose'})
        event('user.message', {'content': task, 'messageId': str(uuid.uuid4())})
        event('assistant.turn_start', {'turnId': '0'})
        said = 'k%da' % turn
        for word in words(turn, 'ka'):
            event('assistant.message_delta', {'messageId': said, 'deltaContent': word})
        event('assistant.message', {'messageId': said, 'content': whole(turn, 'ka')})
        event('tool.execution_start', {'toolCallId': 'call_0', 'toolName': 'bash', 'arguments': {'command': 'pwd'}})
        work()
        event('tool.execution_complete', {'toolCallId': 'call_0', 'success': True, 'result': {'content': 'k-out-%d' % turn}})
        event('assistant.message', {'messageId': 'k%db' % turn, 'content': whole(turn, 'kb')})
        event('subagent.completed', {**about, 'totalToolCalls': 1})

    call = 'call_%d' % turn
    request = {'command': 'ls'}
    event('session.start', {'sessionId': option('--session-id')})
    event('user.message', {'content': option('-p'), 'messageId': str(uuid.uuid4())})
    message('m%da' % turn, 'a', [{'toolCallId': call, 'name': 'bash', 'arguments': request}])
    if 'delegate' in option('-p'):
        given = {'prompt': 'task %d' % turn, 'description': 'look'}
        event('tool.execution_start', {'toolCallId': 'task_%d' % turn, 'toolName': 'task', 'arguments': given})
        subagent('task %d' % turn, 'task_%d' % turn)
        event('tool.execution_complete', {'toolCallId': 'task_%d' % turn, 'success': True, 'result': {'content': 'task-out-%d' % turn}})
    event('tool.execution_start', {'toolCallId': call, 'toolName': 'bash', 'arguments': request})
    work()
    event('tool.execution_complete', {'toolCallId': call, 'success': True, 'result': {'content': 'out-%d' % turn}})
    message('m%db' % turn, 'b', [])
    # Another one with nothing between them.
    id = 'm%dc' % turn
    event('assistant.message_start', {'messageId': id})
    event('assistant.message', {'messageId': id, 'content': 'over %d' % turn, 'toolRequests': []})
    event('assistant.turn_end', {'turnId': '1'})
    line({'type': 'result', 'timestamp': now(), 'sessionId': option('--session-id'), 'exitCode': 0, 'usage': {}})


def pi_rpc():
    inbox = queue.Queue()

    def message(role, content, **more):
        return {'role': role, 'content': content, 'timestamp': ms(), **more}

    def text(value):
        return {'type': 'text', 'text': value}

    def say(turn, part, then, stop):
        line({'type': 'message_start', 'message': message('assistant', [])})
        for word in words(turn, part):
            line({'type': 'message_update', 'assistantMessageEvent': {'type': 'text_delta', 'contentIndex': 0, 'delta': word},
                  'message': message('assistant', [])})
        line({'type': 'message_end', 'message': message('assistant', [text(whole(turn, part))] + then, stopReason=stop)})

    def run():
        while True:
            prompt = inbox.get()
            session = option('--session-id')
            turn = remembered(session)
            with open(pi_file(session), 'a'):
                pass
            line({'type': 'agent_start'})
            line({'type': 'message_start', 'message': message('user', [text(prompt)])})
            line({'type': 'message_end', 'message': message('user', [text(prompt)])})
            if os.path.exists(HOME + '/leaves'):
                # A long answer, and it is gone behind the last line.
                parts = ['%d ' % n for n in range(20000)]
                line({'type': 'message_start', 'message': message('assistant', [])})
                for part in parts:
                    line({'type': 'message_update', 'assistantMessageEvent': {'type': 'text_delta', 'contentIndex': 0, 'delta': part},
                          'message': message('assistant', [])})
                line({'type': 'message_end', 'message': message('assistant', [text(''.join(parts))], stopReason='stop')})
                line({'type': 'agent_end', 'messages': []})
                os._exit(0)
            call = {'type': 'toolCall', 'id': 'call_%d' % turn, 'name': 'bash', 'arguments': {'command': 'ls'}}
            say(turn, 'a', [call], 'toolUse')
            line({'type': 'tool_execution_start', 'toolCallId': call['id'], 'toolName': 'bash', 'args': call['arguments']})
            work()
            line({'type': 'tool_execution_end', 'toolCallId': call['id'], 'toolName': 'bash',
                  'result': {'content': [text('out-%d' % turn)]}, 'isError': False})
            say(turn, 'b', [], 'stop')
            line({'type': 'agent_end', 'messages': []})

    threading.Thread(target=run, daemon=True).start()
    for request in sys.stdin:
        request = json.loads(request)
        if request['type'] == 'prompt':
            if inbox.qsize() and 'streamingBehavior' not in request:
                line({'type': 'response', 'command': 'prompt', 'success': False, 'error': 'Agent is already processing.'})
                continue
            line({'type': 'response', 'command': 'prompt', 'success': True})
            inbox.put(request['message'])


def pi_file(session):
    folder = '%s/.pi/agent/sessions/--%s--' % (HOME, re.sub(r'[/\\:]', '-', os.getcwd().lstrip('/')))
    os.makedirs(folder, exist_ok=True)
    for name in os.listdir(folder):
        if name.endswith('_%s.jsonl' % session):
            return folder + '/' + name
    return '%s/%s_%s.jsonl' % (folder, now().replace(':', '-').replace('.', '-'), session)


def typed(inbox, interrupt=None, chat=None, early=b''):
    """The messages pasted into the terminal, or a `/compact` by hand, each behind what stood in the composer of `chat`, and a Ctrl-C; `early` is in front of the first."""
    # What was pasted before the terminal was raw ends in a newline.
    typed = b''
    while True:
        data = os.read(0, 4096)
        if not data:
            return
        if chat and os.path.exists(HOME + '/hangs'):
            hangs()
            if select.select([0], [], [], 0)[0]:
                data += os.read(0, 4096)
        if b'\x15' in data:
            os.write(1, b'\x1b[K')
            if b'\x1b[200~' in data or data.count(b'\x15') + data.count(b'\x0b') > 60:
                # Read with what is behind it a Ctrl-U does nothing, nor do many.
                data = data.replace(b'\x15', b'')
        # A Ctrl-K takes what is behind the cursor, which is at the end here.
        typed += data.replace(b'\x0b', b'').replace(b'\x05', b'')
        if interrupt and b'\x03' in typed:
            typed = typed.replace(b'\x03', b'')
            interrupt.set()
        while True:
            key = re.search(rb'\x15|\x1b\[200~(.*?)\x1b\[201~[\r\n]|(/compact)\r', typed, re.S)
            if not key:
                break
            line = chat.composer + typed[:key.start()].decode().strip('\r') if chat else ''
            typed = typed[key.end():]
            if key.group() == b'\x15':
                # A line up to the cursor, or the break before it.
                before, end, rest = line.rpartition('\n')
                chat.composer = before + end if rest else before
                continue
            if chat:
                chat.composer = ''
            line, early = early.decode() + line, b''
            inbox.put(line + (key.group(1) or key.group(2) or b'').decode())


def pi_terminal():
    import termios, tty
    tty.setraw(0, termios.TCSANOW)
    session = option('--session-id')
    path = pi_file(session)
    inbox = queue.Queue()

    def entry(**message):
        with open(path, 'a') as file:
            file.write(json.dumps({'type': 'message', 'id': uuid.uuid4().hex[:8], 'timestamp': now(), 'message': message}) + '\n')

    def run():
        while True:
            prompt = inbox.get()
            turn = remembered(session)
            text = lambda value: {'type': 'text', 'text': value}
            entry(role='user', content=[text(prompt)])
            work()
            entry(role='assistant', stopReason='toolUse', content=[text(whole(turn, 'a')), {
                'type': 'toolCall', 'id': 'call_%d' % turn, 'name': 'bash', 'arguments': {'command': 'ls'}}])
            work()
            entry(role='toolResult', toolCallId='call_%d' % turn, toolName='bash', isError=False, content=[text('out-%d' % turn)])
            work()
            entry(role='assistant', stopReason='stop', content=[text(whole(turn, 'b'))])

    threading.Thread(target=run, daemon=True).start()
    if not os.path.exists(path):
        with open(path, 'w') as file:
            file.write(json.dumps({'type': 'session', 'version': 3, 'id': session, 'timestamp': now(), 'cwd': os.getcwd()}) + '\n')
    # What is submitted while it starts is not taken.
    time.sleep(0.3)
    starts()
    termios.tcflush(0, termios.TCIFLUSH)
    os.write(1, b'\x1b]0;stand-in\x07')
    typed(inbox)


class Claude:
    """A conversation of Claude's: its transcript, and what is written there."""
    composer = ''  # What stands there.
    began = None, None  # The prompt it began with last, and what the model is given.

    def __init__(self, session, resumed):
        self.folder = '%s/.claude/projects/%s' % (HOME, re.sub('[^a-zA-Z0-9]', '-', os.getcwd()))
        os.makedirs(self.folder, exist_ok=True)
        self.begin(session)
        if resumed:
            rows = self.goes_on(session)
            if '--resume-session-at' in args:
                last = next(n for n, row in enumerate(rows) if row.get('uuid') == option('--resume-session-at'))
                rows = rows[:last + 1]
            if '--fork-session' in args:
                self.begin(option('--session-id'))
                # Written with the first message.
                self.copied = [{**row, 'sessionId': self.session} for row in rows]
            self.knows(rows)

    def goes_on(self, session):
        """In another conversation."""
        self.begin(session)
        with open(self.path) as file:
            rows = [json.loads(row) for row in file]
        self.knows(rows)
        return rows

    def branch(self):
        """A conversation with what this one has, which it goes on in."""
        with open(self.path) as file:
            rows = [json.loads(row) for row in file]
        self.begin(str(uuid.uuid4()))
        with open(self.path, 'w') as file:
            file.writelines(json.dumps({**row, 'sessionId': self.session}) + '\n' for row in rows)
        self.knows(rows)

    def knows(self, rows):
        rows = [row for row in rows if 'uuid' in row]
        self.tip = at = rows[-1]['uuid']
        parents = {row['uuid']: row.get('logicalParentUuid') or row['parentUuid'] for row in rows}
        branch = set()
        while at:
            branch.add(at)
            at = parents.get(at)
        said = [(row, row['message']['content']) for row in rows if row['uuid'] in branch and 'message' in row]
        self.said = [(row['parentUuid'], text) for row, text in said if row['type'] == 'user' and isinstance(text, str)]
        blocks = [block for _, content in said if isinstance(content, list) for block in content]
        answered = [block['tool_use_id'] for block in blocks if block['type'] == 'tool_result']
        self.cut_off = [block['id'] for block in blocks if block['type'] == 'tool_use' and block['id'] not in answered]

    def begin(self, session):
        self.session, self.tip, self.said, self.copied, self.cut_off = session, None, [], [], []
        self.path = '%s/%s.jsonl' % (self.folder, session)

    def write(self, row):
        rows, self.copied = self.copied + [row], []
        with open(self.path, 'a') as file:
            file.writelines(json.dumps(row) + '\n' for row in rows)

    def row(self, kind, id=None, **more):
        id = id or str(uuid.uuid4())
        self.write({'parentUuid': self.tip, 'isSidechain': False, 'type': kind, 'uuid': id, 'timestamp': now(),
                    'sessionId': self.session, 'cwd': os.getcwd(), 'version': '2.1.358', **more})
        self.tip = id
        return id

    def user(self, content, id=None, **more):
        if isinstance(content, str) and not more:
            # Calls it died in: only its file gets to know.
            cut_off, self.cut_off = self.cut_off, []
            for call in cut_off:
                self.user([{'type': 'tool_result', 'tool_use_id': call, 'content': '[Tool call interrupted]', 'is_error': True}])
            self.said.append((self.tip, content))
            content = self.given(content)
        message = {'role': 'user', 'content': content}
        id = self.row('user', id, message=message, **more)
        return {'type': 'user', 'message': message, 'uuid': id, 'session_id': self.session, 'parent_tool_use_id': None}

    def begins(self, prompts):
        """With all of them as one. A long paste is given to the model as one, and
        what looks like the mark of one is not left so."""
        given = ''
        for prompt in prompts:
            mark = 'pasted_content id="%s"' % uuid.uuid4().hex[:4]
            is_long = len(prompt) >= 1000 or prompt.count('\n') >= 7
            prompt = re.sub('<(/?pasted_content)', r'<\\\1', prompt)
            given += '\n\n<%s>\n%s\n</%s>\n' % (mark, prompt, mark) if is_long else prompt
        if os.path.exists(HOME + '/changes'):
            given = given.replace('please', 'asked').upper()
        self.began = ''.join(prompts), given
        return self.began[0]

    def given(self, prompt):
        began, given = self.began
        return given if prompt == began else prompt

    def block(self, of, block, stop=None):
        message = {'id': of, 'type': 'message', 'role': 'assistant', 'model': 'claude-opus-5-6', 'content': [block], 'stop_reason': stop,
                   'usage': {'input_tokens': 9, 'output_tokens': 9}}
        id = self.row('assistant', message=message)
        return {'type': 'assistant', 'message': message, 'uuid': id, 'session_id': self.session, 'parent_tool_use_id': None}

    def turn(self, prompt, id=None, frame=lambda value: None, delta=lambda of, word: None):
        turn = remembered('claude')
        frame({'type': 'system', 'subtype': 'init', 'session_id': self.session, 'cwd': os.getcwd(), 'tools': [],
               'model': 'claude-opus-5-6', 'permissionMode': 'default', 'claude_code_version': '2.1.358'})
        frame({**self.user(prompt, id), 'isReplay': True})

        def text(part, stop=None):
            of = 'msg_%s_%d%s' % (self.session[:8], turn, part)
            said = whole(turn, part).rstrip()
            for word in words(turn, part):
                delta(of, word if said.find(word) >= 0 else word.rstrip())
            frame(self.block(of, {'type': 'text', 'text': said}, stop))
            return of

        of, call = text('a'), 'call_%d' % turn
        frame(self.block(of, {'type': 'tool_use', 'id': call, 'name': 'bash', 'input': {'command': 'ls'}}))
        work()
        frame(self.user([{'type': 'tool_result', 'tool_use_id': call, 'content': 'out-%d' % turn, 'is_error': False}],
                        toolUseResult={'stdout': 'out-%d' % turn}))
        text('b', 'end_turn')
        self.row('system', subtype='turn_duration', durationMs=9)
        frame({'type': 'result', 'subtype': 'success', 'is_error': False, 'result': 'done', 'session_id': self.session,
               'duration_ms': 9, 'total_cost_usd': 0.01, 'usage': {'input_tokens': 9, 'output_tokens': 9}})

    def ask(self, prompt, id=None, frame=lambda value: None, delta=lambda of, word: None):
        """A short turn, which says what it knows of. One with `kid` is done by a subagent, one with `flow`
        starts the workflow run of its number (`reflow <number>`: that one goes on), one with `calls` makes two at
        once and has the result of the first when it works."""
        frame({'type': 'system', 'subtype': 'init', 'session_id': self.session, 'cwd': os.getcwd(), 'tools': [],
               'model': 'claude-opus-5-6', 'permissionMode': 'default', 'claude_code_version': '2.1.358'})
        knows = [said.split()[1] for _, said in self.said if said.startswith('ask ')]
        frame({**self.user(prompt, id), 'isReplay': True})
        said = prompt.split()[1]
        if 'kid' in prompt:
            call = 'toolu_' + uuid.uuid4().hex[:12]
            frame(self.block('msg_' + uuid.uuid4().hex, {'type': 'tool_use', 'id': call, 'name': 'Agent',
                                                         'input': {'description': said, 'prompt': said}}))
            self.child(said)
            frame(self.user([{'type': 'tool_result', 'tool_use_id': call, 'content': 'it did', 'is_error': False}]))
        if 'flow' in prompt:
            run = Run(self, prompt.split('reflow ')[1] if 'reflow' in prompt else said, frame)
            call = 'toolu_' + uuid.uuid4().hex[:12]
            frame(self.block('msg_' + uuid.uuid4().hex, {'type': 'tool_use', 'id': call, 'name': 'Workflow', 'input': {'script': 'x'}}))
            frame(self.user([{'type': 'tool_result', 'tool_use_id': call, 'is_error': False, 'content':
                              'Workflow launched in background.\nTranscript dir: %s\nRun ID: %s' % (run.folder, run.id)}]))
            threading.Thread(target=run.goes, args=(call,), daemon=True).start()
        if 'calls' in prompt:
            of, calls = 'msg_' + uuid.uuid4().hex, ['toolu_%s_%s' % (said, part) for part in 'ab']
            for call in calls:
                frame(self.block(of, {'type': 'tool_use', 'id': call, 'name': 'Bash', 'input': {'command': call}}))
            for call in calls:
                frame(self.user([{'type': 'tool_result', 'tool_use_id': call, 'content': 'out of ' + call, 'is_error': False}]))
                work()
        of, answer = 'msg_' + uuid.uuid4().hex, ' '.join(['said', said, 'after', *knows])
        delta(of, answer)
        frame(self.block(of, {'type': 'text', 'text': answer}, 'end_turn'))
        frame({'type': 'result', 'subtype': 'success', 'is_error': False, 'result': 'done', 'session_id': self.session,
               'duration_ms': 9, 'total_cost_usd': 0.01, 'usage': {'input_tokens': 9, 'output_tokens': 9}})

    def says(self, status):
        """In the file of its process, which it writes whenever that changes."""
        os.makedirs(HOME + '/.claude/sessions', exist_ok=True)
        with open('%s/.claude/sessions/%d.json' % (HOME, os.getpid()), 'w') as file:
            json.dump({'pid': os.getpid(), 'sessionId': self.session, 'status': status, 'statusUpdatedAt': ms()}, file)

    def interrupted(self, prompt, interrupt):
        """A turn that goes on until it is interrupted: in its `text`, in a `call`, or before it says a word,
        when only the file of its process tells that it is at its prompt, where the prompt stands again."""
        self.user(prompt)
        of = 'msg_' + uuid.uuid4().hex
        if prompt.endswith('text'):
            self.block(of, {'type': 'text', 'text': 'so far'})
        elif prompt.endswith('call'):
            self.block(of, {'type': 'tool_use', 'id': 'toolu_cut', 'name': 'Bash', 'input': {'command': 'sleep'}}, 'tool_use')
        interrupt.wait()
        interrupt.clear()
        if prompt.endswith('text'):
            self.user([{'type': 'text', 'text': '[Request interrupted by user]'}])
        elif prompt.endswith('call'):
            self.user([{'type': 'tool_result', 'tool_use_id': 'toolu_cut', 'content': 'The user does not want this.', 'is_error': True}])
            self.user([{'type': 'text', 'text': '[Request interrupted by user for tool use]'}])
        else:
            self.composer = prompt

    def child(self, said):
        """The transcript of a subagent, `a<said>`."""
        folder = self.path[:-len('.jsonl')] + '/subagents'
        os.makedirs(folder, exist_ok=True)
        rows = [{'role': 'user', 'content': 'do ' + said},
                {'id': 'msg_' + uuid.uuid4().hex, 'role': 'assistant', 'model': 'claude-opus-5-6', 'usage': {},
                 'content': [{'type': 'text', 'text': 'did ' + said}]}]
        with open('%s/agent-a%s.jsonl' % (folder, said), 'w') as file:
            tip = None
            for message in rows:
                row = {'parentUuid': tip, 'isSidechain': True, 'agentId': 'a' + said, 'type': message['role'], 'uuid': str(uuid.uuid4()),
                       'timestamp': now(), 'sessionId': self.session, 'cwd': os.getcwd(), 'version': '2.1.358', 'message': message}
                file.write(json.dumps(row) + '\n')
                tip = row['uuid']

    def fail(self, prompt, id, frame):
        """A turn that ends with an error of the API's."""
        frame({**self.user(prompt, id), 'isReplay': True})
        message = {'id': str(uuid.uuid4()), 'role': 'assistant', 'model': '<synthetic>',
                   'content': [{'type': 'text', 'text': 'API Error: overloaded'}], 'usage': {}}
        more = {'error': 'server_error', 'isApiErrorMessage': True}
        id = self.row('assistant', message=message, **more)
        frame({'type': 'assistant', 'message': message, 'uuid': id, 'session_id': self.session,
               'parent_tool_use_id': None, **more})
        frame({'type': 'result', 'subtype': 'success', 'is_error': True, 'result': 'API Error: overloaded',
               'session_id': self.session, 'duration_ms': 9, 'total_cost_usd': 0, 'usage': {}})

    def command(self, name, output):
        self.user('<local-command-caveat>Ran locally</local-command-caveat>', isMeta=True)
        self.user('<command-name>/%s</command-name>\n<command-args></command-args>' % name, promptId='1')
        self.user('<local-command-stdout>%s</local-command-stdout>' % output, promptId='1')

    def compact(self):
        self.tip, before = None, self.tip
        self.row('system', subtype='compact_boundary', content='Conversation compacted', logicalParentUuid=before,
                 compactMetadata={'trigger': 'manual', 'preTokens': 9000})
        self.user('This session is being continued from a previous conversation.',
                  isCompactSummary=True, isVisibleInTranscriptOnly=True)
        self.command('compact', 'Compacted')

    def compact_fails(self, why):
        self.user('<command-name>/compact</command-name>\n<command-args></command-args>', promptId='1')
        self.row('system', subtype='local_command', content='<local-command-stderr>Error: %s</local-command-stderr>' % why)

    def rewind(self, to):
        """Back to before the message `to`. Its rows stay in the file."""
        at = max(n for n, (_, said) in enumerate(self.said) if said == to)
        self.tip, self.said = self.said[at][0], self.said[:at]


class Run:
    """The run `wf_<of>-run` of a workflow: its agent `f<of>a` is done at once and ends with its result as a call, its
    agent `f<of>b` does `work`. Which of them is done is in the journal. What a run that goes on finds there is not
    done again."""
    def __init__(self, chat, of, frame):
        self.chat, self.of, self.frame, self.id = chat, of, frame, 'wf_%s-run' % of
        self.base = chat.path[:-len('.jsonl')]
        self.folder = '%s/subagents/workflows/%s' % (self.base, self.id)
        os.makedirs(self.folder, exist_ok=True)

    def journal(self, kind, agent, **more):
        with open(self.folder + '/journal.jsonl', 'a') as file:
            file.write(json.dumps({'type': kind, 'agentId': agent, **more}) + '\n')

    def is_done(self, agent):
        with open(self.folder + '/journal.jsonl') as file:
            return any(row['type'] == 'result' and row['agentId'] == agent for row in map(json.loads, file))

    def says(self, agent, *messages):
        with open('%s/agent-%s.jsonl' % (self.folder, agent), 'a') as file:
            for role, content in messages:
                message = {'role': role, 'content': content}
                if role == 'assistant':
                    message.update(id='msg_' + uuid.uuid4().hex, model='claude-opus-5-6', usage={})
                file.write(json.dumps({
                    'parentUuid': None, 'isSidechain': True, 'agentId': agent, 'type': role, 'uuid': str(uuid.uuid4()),
                    'timestamp': now(), 'sessionId': self.chat.session, 'cwd': os.getcwd(), 'version': '2.1.358', 'message': message}) + '\n')

    def begins(self, agent):
        """Whether it is a new one."""
        with open('%s/agent-%s.meta.json' % (self.folder, agent), 'w') as file:
            json.dump({'agentType': 'workflow-subagent', 'description': 'look:' + agent[-1], 'workflowPhase': 'Look',
                       'spawnDepth': 1, 'inWorkflowRun': True}, file)
        is_new = not os.path.exists('%s/agent-%s.jsonl' % (self.folder, agent))
        if is_new or not self.is_done(agent):
            self.journal('started', agent, label='look:' + agent[-1], phase='Look')
        return is_new

    def goes(self, call):
        a, b, task = 'f%sa' % self.of, 'f%sb' % self.of, 'w' + uuid.uuid4().hex[:8]
        self.frame({'type': 'system', 'subtype': 'task_started', 'task_id': task, 'tool_use_id': call, 'task_type': 'local_workflow',
                    'workflow_name': 'looks', 'description': 'looks', 'session_id': self.chat.session, 'uuid': str(uuid.uuid4())})
        if self.begins(a):
            self.says(a, ('user', 'look a'), ('assistant', [{'type': 'tool_use', 'id': 'toolu_' + a, 'name': 'StructuredOutput', 'input': {'saw': 'a'}}]))
            self.journal('result', a, result={'saw': 'a'})
        if self.begins(b):
            self.says(b, ('user', 'look b'), ('assistant', [{'type': 'text', 'text': 'first b'}]))
        elif not self.is_done(b):
            self.says(b, ('user', 'go on'))
        work()
        if not self.is_done(b):
            self.says(b, ('assistant', [{'type': 'text', 'text': 'then b'}]))
            self.journal('result', b, result='then b')
        os.makedirs(self.base + '/workflows', exist_ok=True)
        with open('%s/workflows/%s.json' % (self.base, self.id), 'w') as file:
            json.dump({'runId': self.id, 'status': 'completed', 'workflowProgress': []}, file)
        self.frame({'type': 'system', 'subtype': 'task_notification', 'task_id': task, 'tool_use_id': call, 'status': 'completed',
                    'summary': 'done', 'session_id': self.chat.session, 'uuid': str(uuid.uuid4())})


def claude_chat():
    if '--resume' in args:
        return Claude(option('--resume'), True)
    return Claude(option('--session-id'), False)


def claude_stream():
    chat = claude_chat()
    inbox = queue.Queue()

    def delta(of, word):
        line({'type': 'stream_event', 'event': {'type': 'content_block_delta', 'index': 0, 'delta': {'type': 'text_delta', 'text': word}},
              'api_message_id': of, 'session_id': chat.session, 'parent_tool_use_id': None, 'uuid': str(uuid.uuid4())})

    def tell(id, state):
        line({'type': 'command_lifecycle', 'command_uuid': id, 'state': state, 'uuid': str(uuid.uuid4()), 'session_id': chat.session})

    def run():
        while True:
            text, id = inbox.get()
            tell(id, 'started')
            if text == '/clear':
                chat.begin(str(uuid.uuid4()))
                chat.command('clear', '')
                # Only the next turn's frames name the new one.
            elif text.startswith('fail'):
                chat.fail(text, id, line)
            elif text.startswith('ask '):
                chat.ask(text, id, line, delta)
            else:
                chat.turn(text, id, frame=line, delta=delta)

    starts()
    threading.Thread(target=run, daemon=True).start()
    for request in sys.stdin:
        request = json.loads(request)
        if request['type'] == 'control_request':
            line({'type': 'control_response', 'response': {'subtype': 'success', 'request_id': request['request_id'], 'response': {}}})
        elif request['type'] == 'user':
            content = request['message']['content']
            text = content if isinstance(content, str) else ''.join(block.get('text', '') for block in content)
            tell(request.get('uuid'), 'queued')
            inbox.put((text, request.get('uuid')))


def claude_terminal():
    import subprocess, termios, tty, urllib.request
    tty.setraw(0, termios.TCSANOW)
    interrupt = threading.Event()
    chat = claude_chat()
    with open(option('--settings')) as file:
        hooks = json.load(file)['hooks']

    def hook(event, **more):
        if 'prompt' in more:
            more['prompt'] = chat.given(more['prompt'])
        body = json.dumps({'hook_event_name': event, 'session_id': chat.session, 'transcript_path': chat.path,
                           'cwd': os.getcwd(), **more}).encode()
        for hook in (hook for group in hooks.get(event, []) for hook in group['hooks']):
            try:
                if hook['type'] == 'command':
                    subprocess.run(['sh', '-c', hook['command']], input=body, stdout=subprocess.DEVNULL, timeout=5)
                else:
                    headers = {**hook.get('headers', {}), 'Content-Type': 'application/json'}
                    urllib.request.urlopen(urllib.request.Request(hook['url'], body, headers), timeout=5).read()
            except (OSError, subprocess.TimeoutExpired):
                pass  # No engine.
        if event == 'UserPromptSubmit' and os.path.exists(HOME + '/dies'):
            os.kill(os.getpid(), 9)

    inbox = queue.Queue()

    def run():
        while True:
            chat.says('idle')
            prompts = [inbox.get()]
            # What comes together is one prompt, without a break.
            time.sleep(.05)
            apart = os.path.exists(HOME + '/apart')
            while inbox.queue and not apart and not prompts[0].startswith('/') and not inbox.queue[0].startswith('/'):
                prompts.append(inbox.get())
            prompt = chat.begins(prompts)
            chat.says('busy')
            if prompt == '/clear':
                # What was typed behind it is gone.
                time.sleep(.1)
                inbox.queue.clear()
                hook('SessionEnd', reason='clear')
                chat.begin(str(uuid.uuid4()))
                chat.command('clear', '')
                hook('SessionStart', source='clear')
            elif prompt.startswith('/resume '):
                hook('SessionEnd', reason='resume')
                chat.goes_on(prompt[len('/resume '):])
                hook('SessionStart', source='resume')
            elif prompt == '/branch':
                hook('SessionEnd', reason='resume')
                chat.branch()
                hook('SessionStart', source='fork')
            elif prompt.startswith('/compact'):
                hook('PreCompact', trigger='manual', custom_instructions=prompt[len('/compact '):])
                if prompt == '/compact' and not os.path.exists(HOME + '/hold'):
                    chat.compact()
                    hook('SessionStart', source='compact')
                    hook('PostCompact', trigger='manual')
                elif prompt in ('/compact', '/compact until interrupted'):
                    interrupt.wait()
                    interrupt.clear()
                    chat.composer = prompt.ljust(len('/compact '))
                else:
                    while os.path.exists(HOME + '/hold'):
                        time.sleep(.02)
                    chat.compact_fails(prompt[len('/compact '):])
            elif prompt.startswith('ask '):
                hook('UserPromptSubmit', prompt=prompt)
                chat.ask(prompt)
                hook('Stop')
            elif prompt == 'hand it on':
                # To two subagents, which go on when its answer is over.
                hook('UserPromptSubmit', prompt=prompt)
                chat.user(prompt)
                for kid in 'ab':
                    hook('SubagentStart', agent_id=kid, agent_type='general-purpose')
                work()
                chat.block('msg_' + uuid.uuid4().hex, {'type': 'text', 'text': 'handed on'}, 'end_turn')
                hook('Stop')
                while os.path.exists(HOME + '/subagents'):
                    time.sleep(.02)
                for kid in 'ab':
                    hook('SubagentStop', agent_id=kid, agent_type='general-purpose')
            elif prompt.startswith('wait for '):
                hook('UserPromptSubmit', prompt=prompt)
                chat.interrupted(prompt, interrupt)
            elif prompt.startswith('fail'):
                hook('UserPromptSubmit', prompt=prompt)
                chat.fail(prompt, None, lambda value: None)
                hook('Stop')
            elif prompt.startswith('/rewind '):
                chat.rewind(prompt[len('/rewind '):])
            else:
                hook('UserPromptSubmit', prompt=prompt)
                chat.turn(prompt)
                hook('Stop')

    starts()
    hook('SessionStart', source='resume' if '--resume' in args else 'startup')
    threading.Thread(target=run, daemon=True).start()
    typed(inbox, interrupt, chat)


def opencode():
    store = HOME + '/opencode'
    os.makedirs(store, exist_ok=True)
    lock = threading.RLock()
    subscribers, chats, inbox, busy, cards = [], {}, queue.Queue(), set(), {}
    count = [0]

    def new_id(kind):
        with lock:
            count[0] += 1
            return '%s_%012x%014d' % (kind, ms() * 4096 & (1 << 48) - 1, count[0])

    def publish(kind, **properties):
        with lock:
            for subscriber in subscribers:
                subscriber.put({'id': new_id('evt'), 'type': kind, 'properties': properties})

    def chat(session):
        with lock:
            path = '%s/%s' % (store, session)
            if session not in chats and os.path.exists(path):
                with open(path) as file:
                    chats[session] = json.load(file)
            return chats.get(session)

    def keep(session):
        with lock:
            path = '%s/%s' % (store, session)
            with open(path + '.new', 'w') as file:
                json.dump(chats[session], file)
            os.replace(path + '.new', path)

    def message(session, role, id, **more):
        info = {'id': id, 'sessionID': session, 'role': role, 'time': {'created': ms()}, **more}
        with lock:
            chat(session).append({'info': info, 'parts': []})
            publish('message.updated', sessionID=session, info=info)

    def part(session, of, id, **what):
        what = {'id': id, 'messageID': of, 'sessionID': session, **what}
        with lock:
            parts = next(m for m in chat(session) if m['info']['id'] == of)['parts']
            at = next((i for i, p in enumerate(parts) if p['id'] == id), len(parts))
            parts[at:at + 1] = [what]
            keep(session)
            publish('message.part.updated', sessionID=session, part=what, time=ms())

    def reply(session, turn, part_name, to):
        of, id = new_id('msg'), new_id('prt')
        message(session, 'assistant', of, parentID=to)
        part(session, of, new_id('prt'), type='step-start')
        # Empty in the list until it is whole.
        part(session, of, id, type='text', text='')
        for word in words(turn, part_name):
            publish('message.part.delta', sessionID=session, messageID=of, partID=id, field='text', delta=word)
        part(session, of, id, type='text', text=whole(turn, part_name))
        return of

    def end(session, of):
        with lock:
            info = next(m for m in chat(session) if m['info']['id'] == of)['info']
            info['time']['completed'] = ms()
            keep(session)
            publish('message.updated', sessionID=session, info=info)

    def idle(session):
        with lock:
            busy.discard(session)
        publish('session.status', sessionID=session, status={'type': 'idle'})
        publish('session.idle', sessionID=session)

    def subagent(parent, turn, of):
        """A session of its own, which the call names once it is there."""
        call, start = new_id('prt'), ms()
        given = {'description': 'look', 'prompt': 'task %d' % turn, 'subagent_type': 'general'}
        tool = dict(type='tool', tool='task', callID='call_0')
        part(parent, of, call, **tool, state={'status': 'pending', 'input': {}, 'raw': ''})
        session, asked = new_id('ses'), new_id('msg')
        info = {'id': session, 'parentID': parent, 'title': 'look (@general subagent)', 'agent': 'general'}
        with lock:
            chats[session] = []
            keep(session)
            with open(HOME + '/opencode-children', 'a') as file:
                file.write(json.dumps(info) + '\n')
            busy.add(session)
            publish('session.created', sessionID=session, info=info)
        then = {'input': given, 'metadata': {'parentSessionId': parent, 'sessionId': session}, 'title': 'look'}
        part(parent, of, call, **tool, state={'status': 'running', 'time': {'start': start}, **then})
        message(session, 'user', asked)
        part(session, asked, new_id('prt'), type='text', text='task %d' % turn)
        mine, id = reply(session, turn, 'ka', asked), new_id('prt')
        does = dict(type='tool', tool='bash', callID='call_0')
        then_does = {'input': {'command': 'pwd'}, 'time': {'start': ms()}}
        part(session, mine, id, **does, state={'status': 'running', **then_does})
        work()
        part(session, mine, id, **does, state={'status': 'completed', 'output': 'k-out-%d' % turn, **then_does})
        end(session, mine)
        end(session, reply(session, turn, 'kb', asked))
        idle(session)
        part(parent, of, call, **tool, state={'status': 'completed', 'output': 'task-out-%d' % turn,
                                              'time': {'start': start, 'end': ms()}, **then})

    def children(parent):
        if not os.path.exists(HOME + '/opencode-children'):
            return []
        with open(HOME + '/opencode-children') as file:
            return [info for info in map(json.loads, file) if info['parentID'] == parent]

    def run():
        while True:
            session, asked = inbox.get()
            turn = remembered('opencode')
            request = {'command': 'ls'}
            of = reply(session, turn, 'a', asked)
            if 'delegate' in json.dumps(next(m for m in chat(session) if m['info']['id'] == asked)):
                subagent(session, turn, of)
            # Some models count their calls anew every turn.
            tool = dict(type='tool', tool='bash', callID='call_0')
            id, start = new_id('prt'), ms()
            part(session, of, id, **tool, state={'status': 'pending', 'input': {}, 'raw': ''})
            part(session, of, id, **tool, state={'status': 'running', 'input': request, 'time': {'start': start}})
            if os.path.exists(HOME + '/asks'):
                card = new_id('per')
                with lock:
                    cards[card] = {'id': card, 'sessionID': session, 'permission': 'bash',
                                   'patterns': ['ls'], 'metadata': {'command': 'ls'}}
                    publish('permission.asked', **cards[card])
                while card in cards:
                    time.sleep(0.02)
            work()
            part(session, of, id, **tool, state={'status': 'completed', 'input': request, 'output': 'out-%d' % turn,
                                                 'time': {'start': start, 'end': ms()}})
            end(session, of)
            end(session, reply(session, turn, 'b', asked))
            if inbox.empty():
                idle(session)
            # It titles the first message a little later.
            publish('message.updated', sessionID=session, info=chat(session)[0]['info'])

    class Server(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self, value, status=200):
            body = json.dumps(value).encode()
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            path = self.path.split('?')[0].strip('/').split('/')
            # With `events` as its text it still tells what happens.
            if path != ['event'] or not tells_events():
                hangs()
            if path == ['event']:
                mine = queue.Queue()
                with lock:
                    subscribers.append(mine)
                self.send_response(200)
                self.send_header('Content-Type', 'text/event-stream')
                self.end_headers()
                try:
                    while True:
                        self.wfile.write(('data: ' + json.dumps(mine.get()) + '\n\n').encode())
                        self.wfile.flush()
                except OSError:
                    with lock:
                        subscribers.remove(mine)
            elif path == ['session', 'status']:
                with lock:
                    self.answer({session: {'type': 'busy'} for session in busy})
            elif path == ['permission']:
                with lock:
                    self.answer(list(cards.values()))
            elif path[0] == 'session' and len(path) > 1 and chat(path[1]) is None:
                self.answer({'name': 'NotFoundError'}, 404)
            elif path[0] == 'session' and path[2:] == ['message']:
                with lock:
                    self.answer(chat(path[1]))
            elif path[0] == 'session' and path[2:] == ['children']:
                with lock:
                    self.answer(children(path[1]))
            else:
                self.answer({'id': path[-1]})

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get('Content-Length') or 0)) or '{}')
            path = self.path.split('?')[0].strip('/').split('/')
            if path == ['session']:
                session = new_id('ses')
                with lock:
                    chats[session] = []
                    keep(session)
                self.answer({'id': session})
            elif path[0] == 'session' and path[2] in ('message', 'prompt_async'):
                session, id = path[1], body.get('messageID') or new_id('msg')
                with lock:
                    busy.add(session)
                    message(session, 'user', id)
                    for given in body['parts']:
                        part(session, id, new_id('prt'), type='text', text=given['text'])
                    publish('session.status', sessionID=session, status={'type': 'busy'})
                    inbox.put((session, id))
                self.answer({})
            else:
                if path[2:] == ['abort']:
                    open(HOME + '/aborted', 'w').close()
                if path[2:3] == ['permissions'] and cards.pop(path[3], None):
                    publish('permission.replied', sessionID=path[1], requestID=path[3], reply=body['response'])
                self.answer(True)

    starts()
    threading.Thread(target=run, daemon=True).start()
    http.server.ThreadingHTTPServer(('127.0.0.1', int(option('--port'))), Server).serve_forever()


class Codex:
    """A thread of Codex's: its rollout, and what is written there."""

    def __init__(self, thread=None, tell=lambda method, params: None):
        self.old, self.tell, self.last = os.path.exists(HOME + '/old'), tell, None
        self.running, self.steered = None, queue.Queue()
        if thread:
            self.thread, self.path = thread, sorted(glob.glob('%s/.codex/sessions/*/*/*/*-%s*.jsonl' % (HOME, thread)))[-1]
            self.file = open(self.path, 'a')
        else:
            self.begin(str(uuid.uuid4()))

    def begin(self, thread, builds_on=None, suffix='', rows=()):
        """A file for `thread`, which begins with a part of another one."""
        day = datetime.datetime.now().strftime('%Y/%m/%d')
        folder = '%s/.codex/sessions/%s' % (HOME, day)
        os.makedirs(folder, exist_ok=True)
        stamp = datetime.datetime.now().strftime('%Y-%m-%dT%H-%M-%S-%f')
        self.thread, self.path = thread, '%s/rollout-%s-%s%s.jsonl' % (folder, stamp, thread, suffix)
        # It stays open: that is how a terminal's rollout is known.
        self.file = open(self.path, 'a')
        meta = {'id': thread, 'timestamp': now(), 'cwd': os.getcwd(), 'cli_version': '0.132.0' if self.old else '0.180.0', 'source': 'cli'}
        self.write('session_meta', {**meta, **({'history_base': builds_on} if builds_on else {})})
        for row in rows:
            self.write(row['type'], row['payload'])

    def write(self, kind, payload):
        self.file.write(json.dumps({'timestamp': now(), 'type': kind, 'payload': payload}) + '\n')
        self.file.flush()

    def event(self, kind, **payload):
        self.write('event_msg', {'type': kind, **payload})

    def message(self, role, id, text):
        kind = 'input_text' if role == 'user' else 'output_text'
        named = {} if self.old else {'id': id}
        self.write('response_item', {'type': 'message', **named, 'role': role, 'content': [{'type': kind, 'text': text}]})

    def rows(self):
        with open(self.path) as file:
            return [(json.loads(row), len(row.encode())) for row in file]

    def part(self, last):
        """The rows up to the end of the turn `last`, and their bytes."""
        rows, size = [], 0
        for row, bytes in self.rows():
            rows.append(row)
            size += bytes
            if last and row['payload'].get('type') == 'task_complete' and row['payload']['turn_id'] == last:
                break
        return rows, size

    def physical(self):
        return re.search('[0-9a-f-]{36}$', self.path[:-len('.jsonl')]).group()

    def fork(self, last):
        rows, size = self.part(last)
        fork = Codex.__new__(Codex)
        fork.old, fork.tell, fork.last, fork.running, fork.steered = self.old, self.tell, None, None, queue.Queue()
        if self.old:
            fork.begin(str(uuid.uuid4()), rows=rows)
        else:
            fork.begin(str(uuid.uuid4()), {'thread_id': self.physical(), 'end_byte_offset': size})
        return fork

    def revert(self, turn):
        rows, _ = self.part(None)
        ended = [row['payload']['turn_id'] for row in rows if row['payload'].get('type') == 'task_complete']
        before = ended[:ended.index(turn)] if turn in ended else ended
        _, size = self.part(before[-1])
        self.begin(self.thread, {'thread_id': self.physical(), 'end_byte_offset': size}, '_' + str(uuid.uuid4()))

    def item(self, method, item):
        self.tell('item/' + method, {'threadId': self.thread, 'turnId': self.running, 'item': item})

    def user(self, prompt, client):
        id = str(uuid.uuid4())
        self.message('user', id, prompt)
        content = [{'type': 'text', 'text': prompt}]
        if self.old:
            self.event('user_message', message=prompt, images=[])
            client = None
        else:
            said = {'type': 'UserMessage', 'id': id, 'content': content, **({'client_id': client} if client else {})}
            self.event('item_completed', thread_id=self.thread, turn_id=self.running, item=said)
        item = {'type': 'userMessage', 'id': id, 'clientId': client, 'content': content}
        self.item('started', item)
        self.item('completed', item)

    def text(self, turn, part):
        id, text = 'msg_%s_%d%s' % (self.thread, turn, part), whole(turn, part)
        self.item('started', {'type': 'agentMessage', 'id': id, 'text': ''})
        for word in words(turn, part):
            self.tell('item/agentMessage/delta', {'threadId': self.thread, 'turnId': self.running, 'itemId': id, 'delta': word})
        if self.old:
            self.event('agent_message', message=text)
        else:
            said = {'type': 'AgentMessage', 'id': id, 'content': [{'type': 'Text', 'text': text}]}
            self.event('item_completed', thread_id=self.thread, turn_id=self.running, item=said)
        self.message('assistant', id, text)
        self.item('completed', {'type': 'agentMessage', 'id': id, 'text': text})

    def answer(self, prompt, client):
        self.user(prompt, client)
        turn = remembered('codex')
        self.text(turn, 'a')
        call = 'call_%d' % turn
        self.write('response_item', {'type': 'function_call', 'name': 'shell', 'call_id': call, 'arguments': '{"command": "ls"}'})
        item = {'type': 'commandExecution', 'id': call, 'command': 'ls', 'status': 'inProgress'}
        self.item('started', item)
        work()
        output = json.dumps({'output': 'out-%d' % turn, 'metadata': {'exit_code': 0}})
        self.write('response_item', {'type': 'function_call_output', 'call_id': call, 'output': output})
        self.item('completed', {**item, 'status': 'completed', 'aggregatedOutput': 'out-%d' % turn, 'exitCode': 0})
        self.text(turn, 'b')

    def turn(self, prompt, client=None, id=None):
        self.running = id or str(uuid.uuid4())
        told = self.last = {'id': self.running, 'items': [], 'status': 'inProgress'}
        self.event('task_started', turn_id=self.running)
        self.tell('turn/started', {'threadId': self.thread, 'turn': told})
        self.answer(prompt, client)
        while True:
            try:
                self.answer(*self.steered.get_nowait())
            except queue.Empty:
                break
        self.event('task_complete', turn_id=self.running)
        self.last = {**told, 'status': 'completed', 'completedAt': int(time.time())}
        self.tell('turn/completed', {'threadId': self.thread, 'turn': self.last})
        self.running = None

    def compact(self):
        self.running = str(uuid.uuid4())
        self.event('task_started', turn_id=self.running)
        self.tell('turn/started', {'threadId': self.thread, 'turn': {'id': self.running, 'items': [], 'status': 'inProgress'}})
        self.write('compacted', {'message': 'A summary of it all.'})
        self.event('context_compacted')
        item = {'type': 'contextCompaction', 'id': str(uuid.uuid4())}
        self.item('started', item)
        self.item('completed', item)
        self.event('task_complete', turn_id=self.running)
        self.tell('turn/completed', {'threadId': self.thread, 'turn': {'id': self.running, 'items': [], 'status': 'completed'}})
        self.running = None


def frames(connection):
    """The texts that come in on a websocket."""
    while True:
        head = connection.read(2)
        if len(head) < 2 or head[0] & 15 == 8:
            return
        size = head[1] & 127
        if size > 125:
            size = struct.unpack('!H' if size == 126 else '!Q', connection.read(2 if size == 126 else 8))[0]
        mask = connection.read(4) if head[1] & 128 else bytes(4)
        body = bytes(byte ^ mask[n % 4] for n, byte in enumerate(connection.read(size)))
        if head[0] & 15 == 1:
            yield json.loads(body)


def frame(value, masked=False):
    body = json.dumps(value).encode()
    mask = 128 if masked else 0  # With a mask of zeros.
    size = bytes([mask | len(body)]) if len(body) < 126 else bytes([mask | 126]) + struct.pack('!H', len(body))
    return b'\x81' + size + bytes(4 if masked else 0) + body


def codex_server():
    clients, telling, threads, work_to_do = [], threading.Lock(), {}, queue.Queue()

    def tell(method, params):
        if os.path.exists(HOME + '/drops'):
            # Codex drops a client that reads too slowly, and goes on.
            os.remove(HOME + '/drops')
            with telling:
                for client in clients:
                    client.shutdown(socket.SHUT_RDWR)
                clients.clear()
            time.sleep(4)
        with telling:
            for client in list(clients):
                try:
                    client.sendall(frame({'method': method, 'params': params}))
                except OSError:
                    clients.remove(client)

    def run():
        while True:
            work_to_do.get()()

    def do(method, params):
        """The answer, and what is done after it."""
        thread = threads.get(params.get('threadId'))
        named = lambda thread: {'thread': {'id': thread.thread, 'path': thread.path, 'turns': [thread.last] if thread.last else []}}
        if method == 'initialize':
            return {'userAgent': 'codex/0.180.0'}, None
        if method == 'thread/start':
            thread = Codex(tell=tell)
            threads[thread.thread] = thread
            return named(thread), None
        if method == 'thread/loaded/list':
            return {'data': list(threads)}, None
        if method == 'thread/resume':
            if not thread:
                thread = threads[params['threadId']] = Codex(params['threadId'], tell)
            return named(thread), None
        if method == 'thread/fork':
            fork = (thread or Codex(params['threadId'], tell)).fork(params.get('lastTurnId'))
            threads[fork.thread] = fork
            return named(fork), None
        if method == 'turn/start':
            id, text = str(uuid.uuid4()), params['input'][-1]['text']
            turn = lambda: thread.turn(text, params.get('clientUserMessageId'), id)
            return {'turn': {'id': id, 'items': [], 'status': 'inProgress'}}, turn
        if method == 'turn/steer' and thread.running == params['expectedTurnId']:
            thread.steered.put((params['input'][-1]['text'], params.get('clientUserMessageId')))
            return {'turnId': thread.running}, None
        if method == 'thread/compact/start':
            return {}, thread.compact
        if method == 'thread/revert' and not thread.old:
            thread.revert(params['beforeTurnId'])
            return named(thread), None
        raise LookupError(method)

    class Server(http.server.BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'

        def log_message(self, *args):
            pass

        def do_GET(self):
            if 'Sec-WebSocket-Key' not in self.headers:
                self.send_response(200)
                self.send_header('Content-Length', '0')
                return self.end_headers()
            key = self.headers['Sec-WebSocket-Key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
            self.send_response(101)
            self.send_header('Upgrade', 'websocket')
            self.send_header('Connection', 'Upgrade')
            self.send_header('Sec-WebSocket-Accept', base64.b64encode(hashlib.sha1(key.encode()).digest()).decode())
            self.end_headers()
            for asked in frames(self.rfile):
                if 'id' not in asked or 'method' not in asked:
                    continue
                method, after = asked['method'], None
                hangs()
                try:
                    result, after = do(method, asked.get('params') or {})
                    answer = {'id': asked['id'], 'result': result}
                except (LookupError, AttributeError) as why:
                    answer = {'id': asked['id'], 'error': {'code': -32600, 'message': 'no %s: %r' % (method, why)}}
                with telling:
                    try:
                        self.connection.sendall(frame(answer))
                    except OSError:
                        pass  # It does what it was asked all the same.
                    if method in ('thread/start', 'thread/resume', 'thread/fork') and self.connection not in clients:
                        clients.append(self.connection)
                if after:
                    work_to_do.put(after)

    starts()
    threading.Thread(target=run, daemon=True).start()
    port = int(option('--listen').rsplit(':', 1)[1])
    http.server.ThreadingHTTPServer(('127.0.0.1', port), Server).serve_forever()


def trusts_folder():
    """Ask that, and note what is typed there: an Enter is a yes."""
    os.write(1, b'\x1b[?25l\x1b[2J\x1b[H  Trust this folder?\r\n\r\n'
                b'\xe2\x80\xba 1. Trust and continue\r\n  2. Back to Agent Command Center\r\n')
    while True:
        typed = os.read(0, 4096)
        with open(HOME + '/typed-at-question', 'ab') as file:
            file.write(typed)
        if b'\r' in typed or b'2' in typed:
            return b'2' not in typed


def codex_terminal():
    """With `--remote`, a client of its server; else the whole Codex."""
    import termios, tty
    tty.setraw(0, termios.TCSANOW)
    inbox = queue.Queue()
    early = b''
    if '--remote' not in args and '-c' in args:
        prompt = b'\x1b[2J\x1b[H\xe2\x80\xba Ask Codex to do anything\r\n\r\n  %s\x1b[1;3H\x1b[?25h'
        os.write(1, prompt % b'? for shortcuts')
        # While it starts an Enter does nothing: what was pasted stays in the
        # composer, before the next message. A title says that it is over.
        time.sleep(1)
        while select.select([0], [], [], 0)[0]:
            early += os.read(0, 4096)
        early = b'\n'.join(re.findall(rb'\x1b\[200~(.*?)\x1b\[201~', early, re.S))
        if os.path.exists(HOME + '/asks-trust'):
            trusted = trusts_folder()
            os.write(1, b'\x1b]0;project\x07')
            if not trusted:
                # It lists all tasks, and has no prompt for this one.
                os.write(1, b'\x1b[2J\x1b[H  Command Center')
                while os.read(0, 4096):
                    pass
        elif not os.path.exists(HOME + '/no-titles'):
            os.write(1, b'\x1b]0;project\x07')
        os.write(1, prompt % b'gpt-5.5 default')

    def run():
        starts()
        # Its rollout is there from the first message on.
        prompt = inbox.get()
        thread = Codex()
        while True:
            thread.turn(prompt)
            prompt = inbox.get()

    def ask():
        server = socket.create_connection(('127.0.0.1', int(option('--remote').rsplit(':', 1)[1])))
        server.sendall(b'GET / HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n'
                       b'Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n')
        answers = server.makefile('rb')
        while answers.readline() != b'\r\n':
            pass

        def request(id, method, params):
            server.sendall(frame({'id': id, 'method': method, 'params': params}, masked=True))

        request(1, 'thread/start', {})
        heard = (said for said in frames(answers) if said.get('id') == 1)
        thread = next(heard)['result']['thread']['id']
        threading.Thread(target=lambda: [None for _ in frames(answers)], daemon=True).start()
        while True:
            text = [{'type': 'text', 'text': inbox.get()}]
            request(2, 'turn/start', {'threadId': thread, 'input': text})

    threading.Thread(target=ask if '--remote' in args else run, daemon=True).start()
    typed(inbox, early=early)


if args[:1] == ['serve']:
    opencode()
elif args[:1] == ['app-server']:
    if os.path.exists(HOME + '/no-server'):
        sys.exit('no such command')
    codex_server()
elif args[:2] == ['exec', 'resume']:
    Codex(args[2]).turn(args[3])
elif not args or '--remote' in args or '-c' in args:
    codex_terminal()
elif args[:1] == ['attach']:
    for _ in sys.stdin:
        pass
elif '--version' in args:
    print('2.1.358 (Claude Code)')
elif '--outside' in args:
    text = option('--outside')
    chat = claude_chat()
    (chat.ask if text.startswith('ask ') else chat.turn)(text)
elif '--input-format' in args:
    claude_stream()
elif '--settings' in args:
    claude_terminal()
elif '-p' in args:
    copilot()
elif '--mode' in args:
    pi_rpc()
elif '--session-id' in args:
    pi_terminal()
