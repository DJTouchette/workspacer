#!/usr/bin/env python3
"""What belongs to an item of a turn in which the engine was killed: is it there once, beside its item, and after a stop, a
start, a resume and an import?   rich.py <stream|pty> <case>
approve | approve-pending | deny | deny-pending (killed before or while the card waits) | react | plan | steer | image | model |
error | error-in | review | goal | question | async | interrupt | handoff | think | big (an output over the cap)"""
from hist_lib import *
import base64, struct, zlib
t, case = sys.argv[1:3]; r = HistRig('rich-' + case, t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
P = lambda path, body: r.http('POST', '/sessions/%s/%s' % (id, path), body)
chat = lambda: plain(whole(r, id))
def look(when, n=46): print('%-9s' % when, show(chat(), n), flush=True)
def over(end, q=True): ok = r.has(id, end, 40); ok or check('the turn ends', '      no %s' % end); r.settled(id); time.sleep(.6); look('over')
def esc(n): return 'CALL exec_command ' + json.dumps({'cmd': 'echo m-esc%d > %s/o%d' % (n, r.root, n), 'sandbox_permissions': 'require_escalated', 'justification': 'need it'}) + '\n'
def card(): return r.until(lambda: r.row(id).get('mode') == 'approval' or r.row(id).get('pending'), 20)
def reactions(): c = r.http('GET', '/sessions/%s/conversation?reactions=x' % id)[1]; i = {x.get('message_id') or x.get('uuid'): (x.get('text') or '')[:12] for x in c['items']}; return sorted((x['emoji'], i.get(x['message_id'], '??')) for x in (c.get('reactions') or {}).get('items', []))
try:
    if case in ('plan', 'question', 'async'): c = r.config + '/config.yaml'; x = json.loads(open(c).read()); x['codex'] = {'experimentalApi': True}; open(c, 'w').write(json.dumps(x) + '\n')
    if case in ('question', 'async'): c = r.home + '/.codex/config.toml'; x = open(c).read(); open(c, 'w').write(x + '[features]\ndefault_mode_request_user_input = true\nsend_message_to_user_async = true\n')
    r.start(); id = r.first(**({'skipPermissions': False} if 'approve' in case or 'deny' in case else {})); extra = None
    if 'approve' in case or 'deny' in case:
        d = {'decision': 'yes'} if 'approve' in case else {'decision': 'no', 'reason': 'not now'}
        r.say(id, 'Q2 b\n%sWAIT 4\n%sTOOL echo m-3\nWAIT 1\n%sSLOW 2\nSAY a b c end-2' % (esc(1), FO % 2, esc(2)))
        print('card', card())
        if 'pending' in case: r.restart(); print('card after the kill', card())
        print('said', P('approve', d)); time.sleep(1)
        if case.startswith('deny'): time.sleep(1); r.restart(); print('card 2', card(), P('approve', {'decision': 'yes'})); over('end-2')
        else:
            if 'pending' not in case: r.restart()
            print('card', card()); print('said', P('approve', {'decision': 'no', 'reason': 'no'} if case == 'approve-deny' else d)); over('end-2')
    if case == 'react':
        r.say(id, 'Q2 b\nSAY between\nTOOL echo m-2\nWAIT 4\n%sSAY more\nTOOL echo m-3\nSLOW 3\nSAY a b c end-2' % (FO % 2)); r.has(id, 'between'); time.sleep(1)
        for w, e in (('end-1', '1'), ('between', '2'), ('Q2', '3')): print('react', P('react', {'by': 'user', 'messageId': r.mid(id, w), 'emoji': {'1': '👍', '2': '🎉', '3': '🤔'}[e]})[0])
        time.sleep(.5); r.restart(); r.has(id, 'more', 20); print('react', P('react', {'by': 'user', 'messageId': r.mid(id, 'more'), 'emoji': '😄'})); r.restart(); over('end-2'); extra = reactions; print(extra())
        if len(extra()) != 3 or '??' in str(extra()): check('reactions', '      %s' % extra())
    if case == 'plan':
        print('plan', P('permission-mode', {'mode': 'plan'})); r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sSLOW 3\nSAY before it\\n<proposed_plan>\\n# The plan\\n- one m-p\\n- two\\n</proposed_plan>\\nbehind end-2' % (FO % 2)); time.sleep(1.3); r.restart(); r.until(lambda: 'The plan' in str(chat()), 30); r.settled(id); time.sleep(.6); look('over', 200)
        print('back', P('permission-mode', {'mode': 'yolo'}))
    if case == 'steer':
        r.say(id, 'Q2 b\nTOOL echo m-2; sleep 3\n%sTOOL echo m-3\nSAY end-x' % (FO % 2)); time.sleep(1); r.restart(); r.say(id, 'Q21 steered\nTOOL echo m-21\nWAIT 2\nSAY end-2'); time.sleep(3.2); r.restart(); over('end-2')
    if case == 'image':
        k = lambda a, d: struct.pack('>I', len(d)) + a + d + struct.pack('>I', zlib.crc32(a + d)); up = r.root + '/data/uploads'; os.makedirs(up, 0o700, exist_ok=True); pic = up + '/m-1700000000000-0123abcd.png'
        open(pic, 'wb').write(b'\x89PNG\r\n\x1a\n' + k(b'IHDR', struct.pack('>IIBBBBB', 2, 2, 8, 2, 0, 0, 0)) + k(b'IDAT', zlib.compress(b'\0' * 14)) + k(b'IEND', b''))
        print(P('message', {'text': 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sCALL view_image {"path": "%s"}\nSAY end-2' % (FO % 2, pic), 'images': [{'path': pic}]})); time.sleep(1.3); r.restart(); over('end-2')
    if case == 'model':
        r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sSAY end-2' % (FO % 2)); time.sleep(.7); print(P('model', {'model': 'gpt-5.1-codex-mini'})); time.sleep(.5); r.restart(); print(P('model', {'model': 'gpt-5.4'})); over('end-2')
    if case.startswith('error'):
        r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sTOOL echo m-3\n%sFAIL 400' % (FO % 2, 'WAIT 2\n' if case == 'error-in' else '')); time.sleep(1.3); r.restart(); time.sleep(5); r.settled(id); time.sleep(1); look('failed'); r.turn(id, 'Q21 b\nSAY end-21', 'end-21')
    if case == 'review':
        print(str(P('review', {'target': {'type': 'custom', 'instructions': 'look\nTOOL echo m-2\nWAIT 3\n%sTOOL echo m-3\nSAY {"findings": [], "overall_correctness": "good", "overall_explanation": "fine end-2", "overall_confidence_score": 0.9}' % (FO % 2)}}))[:300]); time.sleep(1.5); r.restart(); r.until(lambda: 'end-2' in str(chat()), 30); r.settled(id); time.sleep(1); look('over', 200)
    if case == 'goal':
        print(str(P('goal', {'objective': 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sTOOL echo m-3\nCALL update_goal {"status": "complete"}\nSAY end-2' % (FO % 2)}))[:300]); time.sleep(1.5); r.restart(); r.until(lambda: 'end-2' in str(chat()), 20); print('clear', str(P('goal/clear', {}))[:200]); time.sleep(3); r.settled(id); look('over', 200)
    if case == 'question':
        P('permission-mode', {'mode': 'plan'}); r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sCALL request_user_input {"questions":[{"id":"m-q","header":"H","question":"Which?","options":[{"label":"Red","description":"r"},{"label":"Blue","description":"b"}]}]}\nWAIT 2\n%sSAY end-2' % (FO % 2, FO % 3)); time.sleep(1.3); r.restart()
        print('asks', r.until(lambda: r.row(id).get('mode') not in ('responding', 'thinking', 'tool', 'working') and r.row(id).get('mode'), 15), str(r.row(id).get('pending'))[:200]); r.restart(); time.sleep(1); print('answer', P('answer', {'option': 2})); time.sleep(.5); r.restart(); over('end-2'); P('permission-mode', {'mode': 'yolo'})
    if case == 'async':
        r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sCALL request_user_input_async {"questions":[{"id":"m-q","header":"H","title":"Which?","question":"Which?","options":["Red","Blue"]}]}\nCALL send_message_to_user_async {"message":"m-told"}\nWAIT 3\n%sSAY end-2' % (FO % 2, FO % 3)); time.sleep(1.3); r.restart(); time.sleep(3.5); r.restart(); over('end-2'); print(sorted(x for x in r.requests()[-1]['tools'] if 'async' in x))
    if case == 'interrupt':
        r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 2\n%sTOOL echo m-3\nSLOW 9\nSAY a b c d e f g h i j k l end-2' % (FO % 2)); time.sleep(1); r.restart(); time.sleep(4); print('interrupt', r.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'})); time.sleep(1.5); r.settled(id); look('cut')
    if case == 'think':
        r.say(id, 'Q2 b\nTHINK hmm one\nTOOL echo m-2\nWAIT 3\nTHINK hmm two\n%sSLOW 3\nTHINK hmm three is a long one\nSLOW 2\nSAY a b c end-2' % (FO % 2)); time.sleep(1.3); r.restart(); time.sleep(4); r.restart(); over('end-2')
    if case == 'big':
        r.say(id, 'Q2 b\nTOOL echo m-2; seq 1 60000\nWAIT 3\n%sTOOL echo m-3; seq 1 60000\nSAY end-2' % (FO % 2)); time.sleep(1.5); r.restart(); over('end-2')
    if case == 'handoff':
        r.say(id, 'Q2 b\nTOOL echo m-2\nWAIT 3\n%sTOOL echo m-3\nSAY the answer end-2' % (FO % 2)); time.sleep(1.3); r.restart(); s, h = P('handoff', {'no_persist': True}); print('in it', s, [w for w in ('end-1', 'm-2', 'Q2 b') if w not in str(h)]); over('end-2'); s, h = P('handoff', {'no_persist': True}); b = str(h); check('handoff', '' if all(b.count(w) for w in ('end-1', 'm-3', 'the answer end-2')) else '      ' + b[-1500:])
    r.turn(id, 'Q3 c\nTOOL echo m-9\nSAY end-3', 'end-3'); was = chat(); before = extra and extra()
    r.restart(); time.sleep(1.5); check('killed at rest', differ(chat(), was)); r.end(id); time.sleep(1); check('stopped', differ(chat(), was)); r.resume(id); check('resumed', differ(chat(), was)); r.turn(id, 'Q4 d\nSAY end-4', 'end-4'); check('a turn more', differ(chat()[:len(was)], was))
    if extra: check('reactions', '' if extra() == before else '      %s' % extra())
    look('last'); judge(r, [id], ' '.join(sys.argv[1:])); look('import')
    if extra: check('reactions of the import', '' if extra() == before else '      %s' % extra())
    done(r)
finally: r.close()
