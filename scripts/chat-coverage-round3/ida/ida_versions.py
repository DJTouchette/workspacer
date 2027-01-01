#!/usr/bin/env python3
"""New, old, new, old, new on one data folder, with words and a /clear under
each. `gone`: stopped before every swap and resumed after it; `live`: runs on
over the swap under its shim; `off`: stopped and only read; `del`: deleted under
the old version; `born`: begun under the old version. After each swap to the new
version every word has to be in the chat once and in order, and the agent has to
remember what was said since its last /clear.
   ida_versions.py <c27|d86> <claude|codex> <stream|pty> <stop|kill> [noclear|oldnoclear]"""
from ida_lib import *
import re
old, provider, how, swap = sys.argv[1:5]; clears = provider == 'claude' and 'noclear' not in sys.argv; oldclears = clears and 'oldnoclear' not in sys.argv
OLD = {'c27': C27, 'd86': D86}[old]; rig = IdaRig('ida-v-' + '-'.join(sys.argv[1:])); said_, since, cost = {}, {}, {}; n = [0]


def turn(name, id, resume=False, launch=False):
    n[0] += 1; w = 'w-%d-' % n[0]; text = 'q%s\nSAY %s' % (w, w); at = len(rig.requests())
    try:
        if launch: id = rig.launch(provider, text, transport=how)
        elif resume: rig.launch(provider, text, resume=id, transport=how)
        else: rig.say(id, text)
    except Exception as e: check(False, '%s: %s could be sent' % (name, w), e); return id
    if not rig.has(id, w, 45): check(False, '%s: %s answered' % (name, w), (rig.row(id).get('mode'), texts(id)[-4:]))
    rig.settled(id); time.sleep(0.4); said_.setdefault(name, []).append(w); want = since.setdefault(name, [])
    sent = [r for r in rig.requests(at) if w in str(r['answer'].get('text'))]; heard = json.dumps(sent[-1]['turns']) if sent else ''
    (check if rig_module.BIN == NEW else note)(all(x in heard for x in want), '   %s at %s remembers %s' % (name, w, want), 'it knows ' + str(sorted(set(re.findall(r'w-\d+-', heard))))); want.append(w); return id


def clear(name, id):
    rig.say(id, '/clear'); time.sleep(3); rig.settled(id, 10); since[name] = []


def note(ok, what, seen=''): print('   (old) %s: %s' % (what.strip(), 'yes' if ok else 'NO, ' + str(seen)))


def end(id):
    if rig.row(id).get('mode') != 'stopped': tried(lambda: rig.end(id))


def texts(id): return [(k[0], m) for k, t in rig.chat(id) if k in ('user_message', 'assistant_text') for m in re.findall(r'w-\d+-', str(t).split('\nSAY')[0])]


def look(when, name, id, new=True):
    want = [(k, w) for w in said_[name] for k in 'ua']; got = texts(id); miss = [x for x in want if x not in got]; twice = sorted({x for x in got if got.count(x) > 1})
    row = rig.row(id) or {}; cost[name] = cost.get(name, []) + [round((row.get('usage') or {}).get('costUSD') or row.get('costUSD') or 0, 5)]
    (check if new else note)(got == want, '%s: %s is whole' % (when, name), 'missing %s, twice %s, order %s' % (miss, twice, [w for k, w in got if k == 'a']))


def to(build, ids):
    for name in ('gone',):
        if name in ids: end(ids[name])
    time.sleep(1.5); rig.kill() if swap == 'kill' else rig.stop(); rig_module.BIN = build; rig.start(); time.sleep(2)
    if 'live' in ids: rig.settled(ids['live'], 15); print('   == now', os.path.basename(build), '; live is', rig.row(ids['live']).get('mode'))


def main():
    rig_module.BIN = NEW; rig.start(); ids = {k: turn(k, None, launch=True) for k in ('gone', 'live', 'off', 'del')}
    if clears: [clear(k, ids[k]) for k in ids]; [turn(k, ids[k]) for k in ids]
    end(ids['off']); end(ids['del']); [look('new', k, ids[k]) for k in ids]
    for round in (1, 2):
        to(OLD, ids); [look('old %d' % round, k, ids[k], False) for k in ids if k != 'del' or round == 1]
        turn('gone', ids['gone'], resume=True); turn('live', ids['live'], resume=rig.row(ids['live']).get('mode') == 'stopped')
        if oldclears: [clear(k, ids[k]) for k in ('gone', 'live')]; [turn(k, ids[k]) for k in ('gone', 'live')]
        if round == 1: ids['born'] = turn('born', None, launch=True); end(ids['born']); end(ids['del']); print('   deleted under the old one:', tried(lambda: rig.bus('sessions.forget', {'sessionId': ids['del']})))
        if round == 1 and not clears:
            try: ids['kin'] = rig.bus('launch.fork', {'sessionId': ids['off']})['sessionId']; said_['kin'], since['kin'] = said_['off'][:], said_['off'][:]; time.sleep(3); turn('kin', ids['kin']); end(ids['kin'])
            except Exception as e: print('   no fork under the old one:', e); ids.pop('kin', None)
        print('   row under the old one', rig.one('select earlier_transcripts from sessions where id=?', ids['gone'], db='state'))
        to(NEW, ids); [look('new %d' % (round + 1), k, ids[k]) for k in ids if k != 'del']
        st, r = rig.http('GET', '/sessions/%s/conversation' % ids['del']); check(not (r.get('items') if isinstance(r, dict) else 0) and not rig.saved(ids['del']), 'deleted stays deleted', str(r)[:200])
        turn('gone', ids['gone'], resume=True); turn('live', ids['live'], resume=rig.row(ids['live']).get('mode') == 'stopped'); turn('off', ids['off'], resume=True); end(ids['off'])
        if clears and round == 1: clear('gone', ids['gone']); turn('gone', ids['gone'])
        [look('new %d, went on' % (round + 1), k, ids[k]) for k in ids if k != 'del']
    rig.restart(hard=False); time.sleep(13); [look('at last', k, ids[k]) for k in ids if k != 'del']; check(ids['del'] not in str(rig.one('select session_id from chats')) and ids['del'] not in str(rig.one('select id from sessions', db='state')), 'deleted for good'); print('   costs', cost)


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


try: main()
finally: rig.close(); report('versions %s' % sys.argv[1:])
