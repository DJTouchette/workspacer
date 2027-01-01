#!/usr/bin/env python3
"""OpenCode, Pi and Copilot, told apart by their arguments.

Each says what its real CLI says (OpenCode 1.19, Pi 1.12, Copilot 1.0.129), as
far as the engine reads it. Turn n of a conversation is a text of WORDS words, a
tool call, and a second text; conversations are remembered on disk, so one that
is continued goes on counting.
"""
import datetime, http.server, json, os, queue, re, sys, threading, time, uuid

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


def line(value):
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

    def event(kind, data):
        line({'type': kind, 'data': data, 'id': str(uuid.uuid4()), 'timestamp': now()})

    def message(id, part, tools):
        event('assistant.message_start', {'messageId': id})
        for word in words(turn, part):
            event('assistant.message_delta', {'messageId': id, 'deltaContent': word})
        event('assistant.message', {'messageId': id, 'content': whole(turn, part), 'toolRequests': tools})

    call = 'call_%d' % turn
    request = {'command': 'ls'}
    event('session.start', {'sessionId': option('--session-id')})
    event('user.message', {'content': option('-p'), 'messageId': str(uuid.uuid4())})
    message('m%da' % turn, 'a', [{'toolCallId': call, 'name': 'bash', 'arguments': request}])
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
    typed = b''
    while True:
        data = os.read(0, 4096)
        if not data:
            return
        typed += data
        while True:
            pasted = re.search(rb'\x1b\[200~(.*?)\x1b\[201~\r', typed, re.S)
            if not pasted:
                break
            inbox.put(pasted.group(1).decode())
            typed = typed[pasted.end():]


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

    def run():
        while True:
            session, asked = inbox.get()
            turn = remembered('opencode')
            request = {'command': 'ls'}
            of = reply(session, turn, 'a', asked)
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
            reply(session, turn, 'b', asked)
            if inbox.empty():
                with lock:
                    busy.discard(session)
                publish('session.status', sessionID=session, status={'type': 'idle'})
                publish('session.idle', sessionID=session)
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


if args[0] == 'serve':
    opencode()
elif args[0] == 'attach':
    for _ in sys.stdin:
        pass
elif '-p' in args:
    copilot()
elif '--mode' in args:
    pi_rpc()
elif '--session-id' in args:
    pi_terminal()
