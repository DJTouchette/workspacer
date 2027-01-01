#!/usr/bin/env python3
"""A model that calls every turn's tool `call_0`: how many of three calls does
the engine's chat have, live, after a kill, stopped and read anew from the
file?   pr3_same_id.py <claude|codex> [pty]"""
import glob, sys
from apps_lib import *
from rig import HERE
p = sys.argv[1]; more = {'transport': 'pty'} if 'pty' in sys.argv else {}
rig = Rig('pr3-sameid-%s-%s%s' % (p, os.path.basename(BIN), ''.join(more.values())))
model = open(HERE + '/fake_model.py').read(); same = re.sub(r"'(call|toolu)_%08d' % \w+", r"'\1_0'", model); assert same != model
open(rig.root + '/same_id.py', 'w').write(same)


def look(id, phase):
    said = ' '.join(str(t) for k, t in rig.chat(id) if k == 'tool_result'); want = ['%d-ran' % n for n in (1001, 1002, 1003)]
    check(p, phase, 'engine has all three calls', all(said.count(w) == 1 for w in want), [(k, str(t)[:40]) for k, t in rig.chat(id)])


def main():
    rig.fake = subprocess.Popen(['python3', rig.root + '/same_id.py', str(rig.model), rig.log]); up(rig); id = None
    for n in (1, 2, 3):
        t = 'question-%d-mango\nTOOL echo $((1000+%d))-ran\nSAY answer-%d-kiwi' % (n, n, n)
        if id: rig.say(id, t)
        else: id = rig.launch(p, t, **more)
        rig.has(id, 'answer-%d-kiwi' % n, 40); rig.settled(id)
    look(id, 'running'); rig.restart(); rig.settled(id); time.sleep(2); look(id, 'killed+up'); rig.end(id); time.sleep(1); look(id, 'stopped')
    rig.stop()
    for f in glob.glob(rig.root + '/data/chats.db*'): os.remove(f)
    up(rig); time.sleep(1); look(id, 'imported'); done(rig, 'pr3_same_id')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
