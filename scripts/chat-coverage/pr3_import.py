#!/usr/bin/env python3
"""Threads an older build ran, read after the update before the background
import got to them: by Juno (question, catch-up, resume), an agent, search and
find. With the provider's files, with only our copies, and with neither.
COV_OLD=<its binaries> pr3_import.py claude|codex"""
import rig as rig_module
from juno_common import *

provider = sys.argv[1]; NEW = rig_module.BIN; rig_module.BIN = os.environ['COV_OLD']
rig = JunoRig('pr3-import-' + provider, config=config(summaryProvider='claude'))
check = Checks('import-' + provider)
WORDS = ['question-1-mango', 'answer-1-kiwi', 'question-2-mango', 'answer-2-kiwi']


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %s' % e


def look(phase, id, there=True):
    """Each of these is the first read of its chat, as each gets one of its own."""
    def asked():
        since = len(rig.requests()); r = tried(lambda: juno.ask(id, 'Why imported?')); given = [whole(x) for x in rig.requests(since) if 'imported' in whole(x)]
        return bool(given) and all(w in given[0] for w in WORDS) and r['source'] == 'transcript', str(r)[:400]
    def caught():
        since = len(rig.requests()); r = tried(lambda: juno.catch_up(id)); p = summaries(rig, since)
        return bool(p) and new_requests(p[-1])[1] == [1, 2] and newest_reply(p[-1])[-1:] == ['2'], str(r)[:400]
    def read():
        bad, text = rig.mcp_call('get_conversation', {'sessionId': id}); return not bad and all(w in text for w in WORDS), '%s %s' % (bad, text[:400])
    def last(): return (lambda t: (not t[0] and 'answer-2-kiwi' in t[1], str(t)[:400]))(rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True}))
    def find(): return (lambda r: ('answer-1-kiwi' in json.dumps(r).replace('"query": "answer-1-kiwi"', ''), str(r)[:400]))(tried(lambda: rig.bus('sessions.find', {'sessionId': id, 'query': 'answer-1-kiwi'})))
    def search(): return (lambda r: (id in json.dumps(r), str(r)[:300]))(rig.bus('sessions.search', {'query': 'answer-1-kiwi'}))
    for what, run in (('a question', asked), ('catch-up', caught), ('get_conversation', read), ('last message', last), ('find', find), ('search', search)):
        if there: check(phase, what, run)
        else: check.note(phase, what, run()[1])


def main():
    global juno
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    names = ['asked', 'caught', 'read', 'found', 'copies', 'nothing', 'resumed']; ids = {}
    for name in names:
        id = ids[name] = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); rig.say(id, ask(2)); rig.has(id, 'answer-2-kiwi'); rig.settled(id); time.sleep(0.5); rig.end(id)
    time.sleep(3); rig.stop(); rig_module.BIN = NEW
    copies = [os.path.join(d, f) for d, _, fs in os.walk(rig.root + '/data') for f in fs if 'jsonl' in f and ids['copies'] in f]; check.note('updated', 'our copies', copies)
    def lose(id, copy):
        """Its thread's file, wherever it is: Codex names it by its thread."""
        for base in ('.claude/projects', '.codex/sessions'):
            for d, _, fs in os.walk(rig.home + '/' + base):
                for f in fs:
                    if f.endswith('.jsonl') and id in open(d + '/' + f).read(): os.remove(d + '/' + f)
        if copy:
            for d, _, fs in os.walk(rig.root + '/data/transcripts'):
                for f in fs:
                    if id in f: os.remove(d + '/' + f)
    lose(ids['copies'], False); lose(ids['nothing'], True)
    rig.start(); juno.id = rig.bus('lookout.open', {}, timeout=200)['sessionId']
    def resumed():
        since = len(rig.requests()); juno.call('resume', sessionId=ids['resumed'], message='question-3-mango\nSAY answer-3-kiwi'); ok = rig.has(ids['resumed'], 'answer-3-kiwi')
        t = json.dumps(rig.chat(ids['resumed'])); return ok and all(t.count('question-%d-' % n) == 1 for n in (1, 2, 3)) and any('answer-1-kiwi' in whole(r) and 'question-3' in whole(r) for r in rig.requests(since)), rig.chat(ids['resumed'])
    for name, n in (('asked', 0), ('caught', 1), ('read', 2), ('found', 4)): look('updated, ' + name, ids[name])
    check('updated', 'Juno resumes it', resumed)
    look('only our copy', ids['copies']); look('no file at all', ids['nothing'], False)
    check.note('no file at all', 'import state', rig.bus('sessions.chatImport'))
    check.note('no file at all', 'the chat as the apps read it', tried(lambda: rig.bus('sessions.conversation', {'sessionId': ids['nothing']})))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
