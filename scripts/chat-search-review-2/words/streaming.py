"""Everything a chat shows while an answer streams must be found at that moment, also a word that is half there; then kill -9,
indexed. streaming.py provider [runs]   Random pieces of what /conversation shows, each searched right after."""
import sys, random
import urllib.parse
from rig import *; import search_oracle as o, oracle2; oracle2.patch_all()
p, runs = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 3; rig = Rig('stream-' + p); R = random.Random(7); tried = missed = half = 0
WORDS = ['walrusweight', 'Überprüfung', '猫が好き', '🎉👍🏽', 're\u2011run', 'café', '1.2.3', '한국어', 'soft\u00adware', 'state—of', '"quoted"', 'x::<u8>']
try:
    rig.start(); s = rig.launch(p, 'SAY hello'); rig.has(s, 'hello', 60); rig.settled(s)
    for run in range(runs):
        text = ' '.join(R.choice(WORDS) + str(R.randrange(999)) for _ in range(220)); before = len(rig.items(s))
        rig.say(s, 'SLOW 12\nSAY ' + text + ' endrun%d' % run); t = time.time()
        while time.time() - t < 25:
            now = [i.get('text') or '' for i in rig.items(s)[before:] if i['kind'] == 'assistant_text']; now = now[-1] if now else ''
            if len(now) > 3:
                a = len(now) - R.choice((1, 2, 3, 5, 8, 20)) if R.random() < .6 else R.randrange(len(now)); q = ' '.join(now[max(a, 0):][:R.choice((1, 2, 3, 8, 20))].replace('"', ' ').split()); ws = oracle2.words(q)
                if oracle2.enough(ws):
                    status, r = rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(q, safe='')); tried += 1; half += 'endrun' not in now
                    mine = [h for h in r['results'] if h['session_id'] == s]
                    # a number that was cut may have grown since
                    later = [i.get('text') or '' for i in rig.items(s) if i['kind'] in ('assistant_text', 'user_message')]
                    if not mine and any(oracle2.matches(ws, oracle2.fold(x)) for x in later): missed += 1; print('MISSED', repr(q), r.get('incomplete'), repr(now[-30:]))
            if 'endrun%d' % run in now: break
            time.sleep(.03)
        rig.settled(s)
    print(p, 'searched', tried, 'of them mid-stream', half, 'missed', missed)
    for phase in ('done', 'killed', 'indexed'):
        if phase == 'killed': rig.restart()
        if phase == 'indexed': time.sleep(12); o.until_indexed(rig, 30)
        known = o.chats(rig, [s]); bad = o.audit(rig, known, o.sampled(known, 40, 3)); print(phase, 'problems', len(bad), bad[:3])
finally: rig.close()
