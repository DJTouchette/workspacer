"""A person's message with a picture, and Workspacer's own text with one: in the chat how, and found as whose?   picture.py provider..."""
import sys
from rig import *
PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='
for p in sys.argv[1:]:
    rig = Rig('picture-' + p); S = lambda q: [h['kind'] for h in rig.bus('sessions.search', {'query': q})['results']]
    try:
        rig.start(); s = rig.launch(p, 'SAY hello'); rig.has(s, 'hello', 150); rig.settled(s); up = rig.bus('files.upload', {'name': 'p.png', 'dataBase64': PNG}); path = up.get('path') or up['file']['path']
        for w, t in (('zqpica', '[Request interrupted by user]\nzqpica what is on this?'), ('zqpicb', '<system-reminder>n</system-reminder> zqpicb')):
            try: rig.bus('sessions.sendMessage', {'sessionId': s, 'text': t + '\nSAY ok' + w, 'images': [{'path': path}]})
            except Exception as e: print(p, 'refused', str(e)[:150]); continue
            rig.has(s, 'ok' + w, 30); rig.settled(s); print(p, w, [i['text'][-90:] for i in rig.items(s) if i['kind'] == 'user_message' and w in i['text']], S(w))
        rig.restart(); print(p, 'killed', S('zqpica'), S('zqpicb'))
    finally: rig.close()
