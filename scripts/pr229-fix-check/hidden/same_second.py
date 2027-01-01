#!/usr/bin/env python3
"""Two or three Claude terminals in one folder under an older build that are
cleared within the same two seconds, maybe twice, maybe with a conversation
begun by hand between them (cleared in that second too); then the update.
  same_second.py <terminals> [hand|handclear|nohand] [twice] [one|onlyhand]   `one`: only the first terminal is cleared, `onlyhand`: none of them
Nobody's words in another chat; what is missing is said; nothing of somebody
else's hidden, or deleted with a terminal."""
from hlib import *
k = int(sys.argv[1]); opts = sys.argv[2:]; byhand = 'hand' in opts or 'handclear' in opts
rig = CRig('same-%s-%s-%s' % ('-'.join(sys.argv[1:]), OLDER, NEXT)); N = {}
who = lambda ws: sorted({w.split('-')[1] for w in ws})


def all_type(ss):
    ts = [threading.Thread(target=typed, args=(s,)) for s in ss]; [t.start() for t in ts]; [t.join() for t in ts]


def clear_all(ss, h=None):
    ts = [threading.Thread(target=keys, args=(rig, s.id, '/clear')) for s in ss] + ([threading.Thread(target=h.type, args=('/clear',))] if h else [])
    [t.start() for t in ts]; [t.join() for t in ts]; time.sleep(4)


def verdict(when):
    """Chats against what each terminal really said; rows against whose they are."""
    L = lists(rig); files = rig.files(); R = rows(rig); out = {}
    for s in ss:
        got = chat_words(rig, s.id); foreign = [w for w in got if w not in s.chat]; lost = [w for w in s.chat if w not in got]; n = notices(rig, s.id); out[s.name] = got
        say_(not foreign, '%s %s: nobody else\'s words' % (when, s.name), foreign); say_(len(got) == len(set(got)) and [w for w in s.chat if w in got] == [w for w in got if w in s.chat], '%s %s: once and in order' % (when, s.name), got)
        say_(len(n) == (1 if lost else 0), '%s %s: %s' % (when, s.name, 'says that something is missing' if lost else 'says nothing of missing parts'), 'lost %s, notices %d' % (lost, len(n)))
        say_(s.id in L['history'], '%s %s: listed' % (when, s.name))
    for id in R:
        if id in [s.id for s in ss] or not files.get(id): continue
        whose = who(files[id]); owner = next((s for s in ss if s.name in whose), None)
        if id not in L['history']: say_(owner and all(w in out[owner.name] for w in files[id]), '%s: the hidden %s (words of %s) is all in the chat it is part of' % (when, N.get(id), whose), files[id])
    if byhand: [say_(i in L['history'], '%s: the conversation by hand %s is listed' % (when, N.get(i)), '') for i in hands() if i in R]
    return out


def hands(): return [i for i, ws in rig.files().items() if who(ws) == ['hand']]


try:
    use(OLDER); rig.start(); byhand and global_hooks(rig); ss = []; h = None
    for i in range(k):
        s = S(rig, 'abc'[i] * 2, 'pty').begin(); N[s.id] = 'ABC'[i]; ss.append(s)
        if i == 0 and byhand: h = Hand(rig, '--session-id', str(uuid.uuid4())); print('by hand', h.ask(1)); time.sleep(1)
    clears = [] if 'onlyhand' in opts else ss[:1] if 'one' in opts else ss
    for n in range(2 if 'twice' in opts else 1):
        clear_all(clears, h if 'handclear' in opts else None); all_type(ss); h and print('by hand', h.ask(2 + n)); time.sleep(2)
    all_type(ss); time.sleep(2); name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N)); h and h.quit()
    for s in ss: rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    time.sleep(32); rig.stop()      # nothing is drained of a terminal that ended half a minute ago: its chat is read by an import
    use(NEXT); rig.start(); import_all(rig); time.sleep(1); show(rig, N, 'updated'); verdict('updated'); rig.restart(hard=False); import_all(rig); import_all(rig); was = verdict('restarted')
    gone = ss.pop(0); before = rows(rig); L = lists(rig)['history']; print('delete', gone.name, forget(rig, gone.id)); rig.restart(); import_all(rig); now = rows(rig); files = rig.files()
    for id in before:
        mine = who(files.get(id) or []) == [gone.name] or id == gone.id
        if id not in now: say_(mine, 'deleted with %s: %s' % (gone.name, N.get(id)), files.get(id))
        elif id not in L: say_(False, 'the hidden %s is still there without its owner' % N.get(id), files.get(id))
    for s in ss: say_(chat_words(rig, s.id) == was[s.name], 'after the delete %s is as it was' % s.name, chat_words(rig, s.id))
    byhand and [say_(i in lists(rig)['history'], 'after the delete: by hand %s listed' % N.get(i), '') for i in hands() if i in before]; panics(rig)
finally: done(rig)
