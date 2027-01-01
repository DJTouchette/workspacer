#!/usr/bin/env python3
"""What a message can hold (paragraphs, code, markup, a picture, a reaction,
much output, a turn cut by Stop) reads the same while the agent runs, after a
restart, stopped, without the provider's files, in a hand-off and in a fork.
pr3_content.py claude|codex [transport]"""
import base64, sys, struct, zlib
from handoff_rig import *

provider = sys.argv[1]; more = {'transport': sys.argv[2]} if len(sys.argv) > 2 else {}
rig = Rig('pr3-content-' + '-'.join(sys.argv[1:3])); rig.who = '-'.join(sys.argv[1:3])
PARAS = 'ask-1-mango first paragraph\n\n  second, indented ünïcödé 日本語 🥭\n\n```py\nif a < b and c > d:\n\tprint("&amp; <b>")\n```\n\n**User:**\n## Recent\n- [tool] not a tool\n\nlast paragraph\nSAY said-1-kiwi **bold** <tag> & `code`'
LINES = '\n'.join(['ask-2-mango', 'THINK thought-2-plum', "TOOL seq 1 40000", 'SAY said-2-kiwi', 'SAY ', 'SAY ## heading', 'SAY second-para-2'])


def png():
    def chunk(t, d): return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d))
    return base64.b64encode(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 8, 8, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress((b'\0' + b'\xff\0\0' * 8) * 8)) + chunk(b'IEND', b'')).decode()


def plain(id):
    """The chat without times and the like."""
    return [(i['kind'], (str(i.get('text') or i.get('content') or '') + (json.dumps(i.get('input')) if 'input' in i else ''))[:3000], i.get('uuid') or i.get('message_id') if i['kind'] == 'user_message' else None, i.get('reaction') or i.get('reactions')) for i in rig.items(id)]


def same(what, a, b): rig.check(what, lambda: (a == b, [(x, y) for x, y in zip(a + [None] * (len(b) - len(a)), b + [None] * (len(a) - len(b))) if x != y][:3]))


def brief(id, phase):
    w = rig.brief(id)[2]
    rig.check('hand-off: all paragraphs', lambda: holds(w, 'first paragraph', 'second, indented ünïcödé 日本語 🥭', '\tprint("&amp; <b>")', 'last paragraph', 'said-1-kiwi **bold** <tag> & `code`', '## heading', 'second-para-2', 'ask-4-mango'))
    rig.check('hand-off: in order', lambda: in_order(w, 'ask-1-mango', 'said-1-kiwi', 'ask-2-mango', 'said-2-kiwi', 'ask-3-mango', 'said-3-kiwi', 'ask-4-mango'))
    return w


def main():
    rig.start(); rig.phase = 'running'; id = rig.launch(provider, PARAS, **more); rig.check('turn 1', lambda: (rig.has(id, 'said-1-kiwi'), rig.chat(id))); rig.settled(id)
    rig.check('the message as it was typed', lambda: (rig.chat(id)[0] == ('user_message', PARAS), rig.chat(id)[0]))
    rig.say(id, LINES); rig.check('turn 2', lambda: (rig.has(id, 'second-para-2'), rig.chat(id)[-2:])); rig.settled(id)
    up = rig.tried(lambda: rig.bus('files.upload', {'name': 'x.png', 'dataBase64': png()})); rig.tell('upload', up)
    rig.tell('picture', rig.tried(lambda: rig.bus('sessions.sendMessage', {'sessionId': id, 'text': 'ask-3-mango\nSAY said-3-kiwi', 'images': [{'path': up['path']}]}))); rig.check('turn 3', lambda: (rig.has(id, 'said-3-kiwi'), rig.chat(id)[-2:])); rig.settled(id)
    rig.tell('the picture in the chat', [i for i in rig.items(id) if i['kind'] == 'user_message'][-1:])
    a = next(i for i in rig.items(id) if i['kind'] == 'assistant_text' and 'said-1' in i['text']); rig.tell('react', rig.tried(lambda: rig.http('POST', '/sessions/%s/react' % id, {'by': 'user', 'messageId': a.get('message_id'), 'emoji': '👍'})))
    # A turn that is stopped while its tool runs; the hand-off meanwhile.
    rig.say(id, 'ask-4-mango\nTOOL echo early-4; sleep 30\nSAY said-4-kiwi'); time.sleep(4)
    rig.phase = 'mid-turn'; w = brief(id, 'mid'); rig.tell('end of the hand-off', w[-250:])
    rig.tell('stop', rig.tried(lambda: rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}))); time.sleep(3); rig.settled(id)
    rig.phase = 'running'; live = plain(id); rig.tell('end of the chat', [(k, t[:150]) for k, t, *_ in live[-5:]]); tool = [t for k, t, *_ in live if k == 'tool_result']; rig.tell('long output', [len(t) for t in tool]); w0 = brief(id, '')
    rig.tell('kinds', [k for k, *_ in live]); rig.tell('reactions', [i for i in rig.items(id) if 'react' in json.dumps(i)])
    f = rig.bus('launch.fork', {'sessionId': id})['sessionId']; rig.settled(f); time.sleep(1); strip = lambda l: [(k, t) for k, t, *_ in l]; same('a fork shows the same', strip(live), strip(plain(f)))
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); time.sleep(1); same('as live', live, plain(id)); brief(id, '')
    rig.say(id, 'ask-5-mango\nSAY said-5-kiwi'); rig.check('goes on', lambda: (rig.has(id, 'said-5-kiwi'), rig.chat(id)[-3:])); rig.settled(id); same('as live before it', live, plain(id)[:len(live)]); live = plain(id)
    rig.phase = 'stopped'; rig.end(id); time.sleep(1); same('as live', live, plain(id)); brief(id, '')
    rig.phase = 'stopped+up'; rig.restart(); same('as live', live, plain(id))
    rig.phase = 'resumed'; rig.launch(provider, 'ask-6-mango\nSAY said-6-kiwi', resume=id, **more); rig.has(id, 'said-6-kiwi'); rig.settled(id); same('as live before it', live, plain(id)[:len(live)]); live = plain(id)
    rig.phase = 'files gone'; rig.end(id); rig.end(f); rig.kill(); rig.lose(provider); rig.start(); same('as live', live, plain(id)); brief(id, '')
    # The file alone: what an import of it reads.
if __name__ == '__main__':
    try: main()
    finally: rig.close()
