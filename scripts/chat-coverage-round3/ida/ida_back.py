#!/usr/bin/env python3
"""The shortest way to what ida_versions.py found. Claude: a word, /clear, a word
(new); stop; the old version: resume, a word; stop; new: resume, a word, /clear,
words, /clear, a word.   ida_back.py <c27|d86> <stream|pty> [noresume]"""
from ida_lib import *
import re
old, how = sys.argv[1:3]; OLD = {'c27': C27, 'd86': D86, 'new': NEW}[old]; rig = IdaRig('ida-back-%s-%s' % (old, how)); all_ = []
def words(id): return [m for k, t in rig.chat(id) if k == 'assistant_text' for m in re.findall(r'w-\w+-', str(t))]
def say(w, resume=False):
    text = 'q%s\nSAY %s' % (w, w); rig.launch('claude', text, resume=id, transport=how) if resume else rig.say(id, text); ok = rig.has(id, w, 20); rig.settled(id); all_.append(w); print('   %s: %s' % (w, 'shown' if ok else 'NOT SHOWN IN 20 s'), paths(), 'cost', cost())
def paths():
    try: r = rig.one('select transcript_path, earlier_transcripts from sessions where id=?', id, db='state')[0]; return [os.path.basename(p)[:4] for p in json.loads(r[1] or '[]')], os.path.basename(r[0] or '')[:4]
    except Exception as e: return str(e)
def cost(): return re.findall(r'"(\w*cost\w*)": ?([\d.e-]+)', json.dumps(rig.row(id)), re.I)[:3]
def swap(build): rig.end(id); time.sleep(1.5); rig.stop(); rig_module.BIN = build; rig.start(); time.sleep(1.5); print('  ==', os.path.basename(build), paths())
def clear(): rig.say(id, '/clear'); time.sleep(3)
try:
    rig_module.BIN = NEW; rig.start(); id = rig.launch('claude', 'qw-1-\nSAY w-1-', transport=how); rig.has(id, 'w-1-'); rig.settled(id); all_.append('w-1-'); clear(); say('w-2-')
    swap(OLD); say('w-old-', resume=True); swap(NEW); check(words(id) == all_, 'read by the new one', words(id)); say('w-3-', resume=True); knows = re.findall(r'q(w-\w+-)', json.dumps(rig.requests()[-1]['turns'])); check('w-old-' in knows, 'the agent knows what was said last', knows)
    check(words(id) == all_, 'resumed', words(id)); clear(); say('w-4-'); say('w-5-'); check(words(id) == all_, 'after the next /clear', words(id)); clear(); say('w-6-'); check(words(id) == all_, 'after one more', words(id))
    rig.end(id); time.sleep(2); rig.restart(hard=False); time.sleep(13); rig.import_all(); time.sleep(1); check(words(id) == all_, 'stopped, restarted, imported', words(id))
    rig.stop(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); check(sorted(words(id)) == sorted(all_), 'for comparison: an import without the saved chat', words(id)); print('   in order:', words(id) == all_)
finally: rig.close(); report('back %s %s' % (old, how))
