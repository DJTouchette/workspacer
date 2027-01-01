"""/m-next: replies between tools, commands, long subagent chats, paging of results, titles, notices."""
from search_ui_next import *
import urllib.parse, datetime
rig, ids = make('ui-next4', cls=WebRig, n=20); b = Browser(rig)
def raw(id, entries):
    path = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % id)[0]; old = [json.loads(l) for l in open(path)]
    last = [r['uuid'] for r in old if r.get('uuid')][-1]; base = next(r for r in old if r.get('type') == 'user'); at = datetime.datetime.now(datetime.timezone.utc)
    with open(path, 'a') as f:
        for n, (who, content) in enumerate(entries):
            u = str(uuid.uuid4()); r = {k: base[k] for k in ('cwd', 'sessionId', 'version', 'userType', 'isSidechain') if k in base}
            r.update(parentUuid=last, uuid=u, type=who, timestamp=(at + datetime.timedelta(milliseconds=200 * n)).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z')
            r['message'] = {'role': 'user', 'content': content} if who == 'user' else {'id': 'msg_' + u[:12], 'type': 'message', 'role': 'assistant', 'model': 'claude-sonnet-4-6', 'content': content, 'stop_reason': None, 'usage': {'input_tokens': 1, 'output_tokens': 1}}
            f.write(json.dumps(r) + '\n'); last = u
try:
    T = lambda t: [{'type': 'text', 'text': t}]
    def tool(n, out): return [('assistant', [{'type': 'tool_use', 'id': 'toolu_%s' % n, 'name': 'Bash', 'input': {'command': 'echo secretcmd'}}]), ('user', [{'type': 'tool_result', 'tool_use_id': 'toolu_%s' % n, 'content': out}])]
    raw(ids['long'], [('user', 'look into the gecko'), ('assistant', T('First I check the gecko logs')), *tool(1, 'gecko outputonly'), ('assistant', T('The gecko is between tools')), *tool(2, 'nothing'), ('assistant', T('All done with that')),
        ('user', '<command-name>/deploy</command-name>\n<command-message>deploy</command-message>\n<command-args>zebrafish now</command-args>'), ('user', '<local-command-stdout>deployed zebrafish</local-command-stdout>'), ('user', 'thanks a lot'), ('assistant', T('x ' * 9000 + 'needleend here')),
        ('user', 'same words'), ('assistant', T('same words')), ('user', 'same words'), ('assistant', T('same words'))])
    # a long chat of a subagent
    kid = glob.glob(rig.home + '/.claude/projects/*/%s/subagents/*.jsonl' % ids['sub'])[0]; old = [json.loads(l) for l in open(kid)]; last = old[-1]['uuid']
    rig.end(ids['sub'])
    with open(kid, 'a') as f:
        for n in range(700):
            r = dict(next(x for x in old if x['type'] == 'assistant')); u = str(uuid.uuid4()); r.update(uuid=u, parentUuid=last, timestamp=datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'); r['message'] = dict(r['message'], id='msg_k%d' % n, content=T('kidword number%dz' % n)); f.write(json.dumps(r) + '\n'); last = u
    time.sleep(6); rig.http('GET', '/search?q=gecko'); o.until_indexed(rig, 30)
    p = N(b, init=WATCH + '''new MutationObserver(ms=>ms.forEach(m=>m.addedNodes.forEach(n=>{const t=(n.textContent||"").trim(); if(t.length<190 && /message|Opened|further/.test(t)) (window.__n ||= []).push(t)}))).observe(document,{childList:true,subtree:true});''')
    for q, nth in (('between tools', 0), ('number3z', 0), ('number20z', 0), ('number300z', 0), ('number650z', 0)) if len(sys.argv) > 1 else (('gecko', 0), ('gecko', 1), ('gecko', 2), ('first check', 0), ('between tools', 0), ('secretcmd', 0), ('outputonly', 0), ('zebrafish', 0), ('needleend', 0), ('same words', 0), ('same words', 1), ('same words', 2), ('number3z', 0), ('number650z', 0)):
        hits = p.search(q)
        if len(hits) <= nth: print('NOHIT', q, nth, len(hits), flush=True); continue
        got = p.land(nth, 5); print(repr(q), nth, hits[nth][0].replace('\n', ' | ')[-90:], '->', [(g[0][-60:], g[1]) for g in got[0]] or got, got[2], flush=True); p.shot('n4-%s-%d' % (re.sub(r'\W', '', q), nth))
        if q in ('between tools', 'first check', 'needleend'): time.sleep(.3); p.shot('next4-' + q.replace(' ', '-'))
    print(p.said())
finally: b.close(); rig.close()
