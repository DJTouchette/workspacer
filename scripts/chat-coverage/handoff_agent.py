#!/usr/bin/env python3
"""An ACP agent for the hand-off tests, over stdio. Like `agy`, and it also
reports plans, costs and edits, and says all of them again in `session/load`
(as the protocol asks). It stands in for a custom ACP agent and, copied over
`bin/agy`, for Antigravity.

  TOOL <command>      a shell command             PLAN <a>|<b>   a plan, first step in progress
  EDIT <path>         a file edit                 COST <n>       usage_update: n is the total in USD
  READ <path>         a file read                 SAY <text>     the answer
  SLOW <seconds>      waits that long             MANY <n>       n tool calls that do nothing

EDIT and READ name their tool as Gemini CLI does over ACP (a title, a kind and
`locations`); with a line KEYS, as Antigravity does (`write_file {Path}`)."""
import json, os, re, subprocess, sys, time, uuid
KEEP = os.path.expanduser('~/.agy-stand-in'); os.makedirs(KEEP, exist_ok=True)
def out(v): sys.stdout.write(json.dumps(dict(v, jsonrpc='2.0')) + '\n'); sys.stdout.flush()
def path(s): return '%s/%s.jsonl' % (KEEP, s)
def update(s, u, keep=True):
    if keep:
        with open(path(s), 'a') as f: f.write(json.dumps(u) + '\n')
    out({'method': 'session/update', 'params': {'sessionId': s, 'update': u}})
def text(kind, t): return {'sessionUpdate': kind, 'content': {'type': 'text', 'text': t}}
def told(v):
    """What was asked of this agent and said by it, for a test to look at."""
    with open(KEEP + '/told.jsonl', 'a') as f: f.write(json.dumps(v) + '\n')
def call(s, name, kind, raw, more, run):
    t = 'tc-' + uuid.uuid4().hex[:8]
    update(s, dict({'sessionUpdate': 'tool_call', 'toolCallId': t, 'title': name, 'kind': kind, 'status': 'in_progress'}, **({'rawInput': raw} if raw else {}), **more))
    said = run()
    update(s, {'sessionUpdate': 'tool_call_update', 'toolCallId': t, 'status': 'completed', 'content': [{'type': 'content', 'content': {'type': 'text', 'text': said}}]})
    return said
def shell(c):
    r = subprocess.run(c, shell=True, capture_output=True, text=True); return r.stdout + r.stderr
def write(p): open(p, 'a').write('edited\n'); return 'wrote ' + p
if '--version' in sys.argv: print('1.5.13 (stand-in)'); sys.exit()
for line in sys.stdin:
    r = json.loads(line); m, i, p = r.get('method'), r.get('id'), r.get('params') or {}
    if m == 'initialize': out({'id': i, 'result': {'protocolVersion': 1, 'agentCapabilities': {'loadSession': True, 'promptCapabilities': {}}}})
    elif m == 'session/new':
        s = 'agy-' + uuid.uuid4().hex[:12]; open(path(s), 'w').close(); told({'new': s}); out({'id': i, 'result': {'sessionId': s}})
    elif m == 'session/load':
        s = p['sessionId']; there = os.path.exists(path(s)); told({'load': s, 'there': there})
        if not there: out({'id': i, 'error': {'code': -32000, 'message': 'no such session'}}); continue
        for l in open(path(s)).read().splitlines(): update(s, json.loads(l), False)
        out({'id': i, 'result': {}})
    elif m == 'session/prompt':
        s = p['sessionId']; asked = '\n'.join(b.get('text', '') for b in p['prompt'])
        told({'prompt': asked, 'session': s, 'remembers': open(path(s)).read()})
        with open(path(s), 'a') as f: f.write(json.dumps(text('user_message_chunk', asked)) + '\n')
        said, keys, cost = None, re.search(r'^\s*KEYS', asked, re.M), None
        for word, rest in re.findall(r'^\s*(TOOL|EDIT|READ|PLAN|COST|THINK|SLOW|MANY) (.*)$', asked, re.M):
            if word == 'TOOL': said = call(s, rest, 'execute', {'command': rest}, {}, lambda: shell(rest))
            elif word == 'EDIT' and keys: call(s, 'write_file', 'edit', {'Path': rest, 'Content': 'edited'}, {}, lambda: write(rest))
            elif word == 'READ' and keys: call(s, 'read_file', 'read', {'Path': rest}, {}, lambda: open(rest).read())
            elif word == 'EDIT': call(s, 'Writing to ' + os.path.basename(rest), 'edit', None, {'locations': [{'path': rest}]}, lambda: write(rest))
            elif word == 'READ': call(s, 'Reading ' + os.path.basename(rest), 'read', None, {'locations': [{'path': rest}]}, lambda: open(rest).read())
            elif word == 'PLAN': update(s, {'sessionUpdate': 'plan', 'entries': [{'content': c.strip(), 'priority': 'medium', 'status': 'pending' if n else 'in_progress'} for n, c in enumerate(rest.split('|'))]})
            elif word == 'COST': cost = float(rest)
            elif word == 'THINK': update(s, text('agent_thought_chunk', rest))
            elif word == 'MANY': [call(s, 'step %d' % n, 'execute', {'command': 'step-%d-of-many' % n}, {}, lambda: 'ok') for n in range(int(rest))]
            elif word == 'SLOW': time.sleep(float(rest))
        brief = re.search(r'write a handoff brief to (\S+)', asked)
        if brief: open(brief.group(1), 'w').write('agent-wrote-this\n'); asked = 'SAY Handoff brief written.'
        say = '\n'.join(re.findall(r'^\s*SAY (.*)$', asked, re.M)) or ('tool said: ' + said if said else 'echo: ' + asked[:400])
        for w in re.findall(r'\s*\S+\s*', say): update(s, text('agent_message_chunk', w))
        if cost is not None: update(s, {'sessionUpdate': 'usage_update', 'used': 1000, 'size': 200000, 'cost': {'amount': cost, 'currency': 'USD'}})
        out({'id': i, 'result': {'stopReason': 'end_turn'}})
    elif i is not None: out({'id': i, 'result': {}})
