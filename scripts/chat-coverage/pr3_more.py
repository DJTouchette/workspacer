#!/usr/bin/env python3
"""pr3_shapes.py for the rarer items: an image, a message into a running turn,
several calls in one answer, a card allowed and one refused, a question, a
failed turn, a task in the background, an MCP tool, /clear.
   pr3_more.py claude|codex [transport]"""
import base64, sys, struct, zlib
if len(sys.argv) < 2: sys.argv.append('claude')
import pr3_shapes as P
from agents_lib import *

provider, transport = P.provider, P.transport
rig = P.rig = AgentsRig('pr3-more-' + '-'.join(sys.argv[1:])); flat, compare = P.flat, P.compare


def start(*a, **k):
    if not rig.fake or rig.fake.poll() is not None: rig.fake = subprocess.Popen(['python3', HERE + '/pr3_more_model.py', str(rig.model), rig.log])
    return AgentsRig.start(rig, *a, **k)
rig.start = start


def png():
    chunk = lambda t, d: struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 2, 2, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(b'\0' * 14)) + chunk(b'IEND', b'')


def main():
    rig.start(); more = {'transport': transport} if transport else {}
    id = rig.launch(provider, 'SAY more-one', skipPermissions=False, **more); print('     one', rig.has(id, 'more-one')); rig.settled(id)
    def turn(text, mark, wait=40, answer=None, **send):
        rig.settled(id)
        s = rig.http('POST', '/sessions/%s/message' % id, dict({'text': text + ('\nSAY ' + mark if mark else '')}, **send))
        if s[0] != 200: print('      refused', s)
        if answer:
            p = until(lambda: rig.row(id).get('pending') or rig.row(id).get('mode') == 'approval' or 'question' in str(rig.row(id).get('mode')), 20); print('     card:', str(rig.row(id).get('mode')), str(p)[:150]); print('      ', answer())
        print('    ', mark, rig.has(id, mark, wait) if mark else '', flush=True); rig.settled(id, 20)
    up = rig.root + '/data/uploads'; os.makedirs(up, 0o700, exist_ok=True); pic = up + '/m-1700000000000-0123abcd.png'; open(pic, 'wb').write(png())
    turn('look at this', 'more-pic', images=[{'path': pic}])
    yes = lambda d: lambda: rig.http('POST', '/sessions/%s/approve' % id, {'decision': d, 'reason': 'not now'})
    out = rig.root + '/outside-%s.txt'
    shell = lambda n: ('CALL exec_command ' + json.dumps({'cmd': 'touch ' + out % n, 'sandbox_permissions': 'require_escalated', 'justification': 'need it'})) if provider == 'codex' else 'TOOL touch ' + out % n
    turn(shell('a'), 'more-allowed', answer=yes('yes')); turn(shell('b'), 'more-refused', answer=yes('no'), wait=15)
    if provider == 'claude': turn('CALL AskUserQuestion {"questions":[{"question":"Which?","header":"H","multiSelect":false,"options":[{"label":"Red","description":"r"},{"label":"Blue","description":"b"}]}]}', 'more-asked', answer=lambda: rig.http('POST', '/sessions/%s/answer' % id, {'option': 2}))
    one = ['Read', {'file_path': rig.project + '/README.md'}] if provider == 'claude' else ['exec_command', {'cmd': 'cat README.md'}]
    two = ['Read', {'file_path': rig.project + '/nope'}] if provider == 'claude' else ['exec_command', {'cmd': 'cat /nope'}]
    turn('PAR ' + json.dumps([one, two, one]), 'more-par')
    turn('CALL get_snapshot {"sessionId": "%s"}' % id, 'more-mcp')
    rig.settled(id); rig.http('POST', '/sessions/%s/message' % id, {'text': 'SLOW 5\nSAY ' + 'long ' * 10}); time.sleep(2)
    print('     steer', rig.http('POST', '/sessions/%s/message' % id, {'text': 'steered in\nSAY more-steered'}), rig.has(id, 'more-steered', 30)); rig.settled(id)
    turn('FAIL 400', None); time.sleep(3); turn('after the failure', 'more-after')
    if provider == 'claude': turn('CALL Bash {"command": "echo bg-out; sleep 3", "run_in_background": true, "description": "b"}', 'more-bg'); time.sleep(6)
    time.sleep(2); rig.settled(id)
    live = flat(id); json.dump(P.full(id), open(rig.root + '/live.json', 'w'), indent=1, ensure_ascii=False)
    for l in live: print('     | ' + l[:420])
    rig.restart(); time.sleep(4); compare('killed+up', live, flat(id))
    if provider == 'claude':
        before = flat(id); rig.http('POST', '/sessions/%s/message' % id, {'text': '/clear'}); time.sleep(3); rig.settled(id); turn('fresh start', 'more-cleared'); compare('/clear keeps the chat (additions only)', before, flat(id)[:len(before)])
    turn('goes on', 'more-last'); live = flat(id)
    rig.end(id); time.sleep(2); compare('stopped', live, flat(id))
    rig.restart(); compare('stopped+up', live, flat(id))
    rig.stop(); data = rig.root + '/data'; shutil.copytree(data, rig.root + '/data-kept'); shutil.copytree(rig.home, rig.root + '/home-kept', symlinks=True)
    for own in ('.claude/projects', '.codex/sessions', '.codex/archived_sessions'): shutil.rmtree(rig.home + '/' + own, ignore_errors=True)
    shutil.rmtree(data + '/transcripts', ignore_errors=True)
    rig.start(); compare('files gone', live, flat(id)); rig.stop()
    shutil.rmtree(rig.home); shutil.copytree(rig.root + '/home-kept', rig.home, symlinks=True); shutil.rmtree(data); shutil.copytree(rig.root + '/data-kept', data)
    for f in os.listdir(data):
        if f.startswith('chats.db'): os.remove(data + '/' + f)
    rig.start(); compare('imported', live, flat(id))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
