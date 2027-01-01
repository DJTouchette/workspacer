"""A rewind typed in a Claude terminal. Set `rig` first."""
from clib import *
rig = None
key = lambda s, k: rig.http('POST', '/sessions/%s/input' % s.id, {'data': k, 'text': k})
screen = lambda s: re.sub(r'\x1b\[[0-9;?]*[a-zA-Z]|\x1b[\]P][^\x07]*\x07|\x1b.', ' ', rig.http('GET', '/sessions/%s/output' % s.id)[1]['text'])


def rewind(s, back=1):
    """Goes back to before its last message."""
    rig.settled(s.id); rig.say(s.id, '/rewind'); time.sleep(1.2)
    for _ in range(back): key(s, '\x1b[A'); time.sleep(.3)
    key(s, '\r'); time.sleep(1); a = screen(s)[-700:]; key(s, '\r'); time.sleep(1.5)
    key(s, '\x03'); time.sleep(.5)      # the message is put back into the composer
    gone = s.chat[-2 * back:]; s.chat = s.chat[:-2 * back]; s.mem = s.mem[:-2 * back]; return a


