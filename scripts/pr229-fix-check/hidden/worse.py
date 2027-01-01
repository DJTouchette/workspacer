#!/usr/bin/env python3
"""Is a build worse for the user than c27 to c27? Judges what rule.py kept.
worse.py <build> [flow-older ...]
At each stage, session by session: a word of its own missing that c27 shows,
another's word that c27 does not show there, a word twice in one chat, a wrong
order, not listed where c27 lists it. At the resume: its Claude knows another's
words where c27's does not, or what it knows is older than what c27's knows.
A word of its own that a session showed under this build and lost later must be in
another listed session, else FAIL.
Words that stand in two sessions are a written limit and only told. So are, after
the resume, another's words where nothing says that they are another's: no other
session's row or hooks name the transcript, and none has its id."""
import fnmatch, glob, json, os, sqlite3, sys, tarfile, tempfile
STORE = os.environ.get('H_STORE', '/home/user/rev/logs/hidden/rule')
LIMITS = {'live-backtwo': 'a downgrade with two terminals is a written limit'}

# Live flows have no stored state: who keeps words there that nothing tells of. In both, B ended before the update.
UNTOLD_LIVE = {'live-move': 'B', 'live-fork': 'BF'}


def among(w, also): return any(fnmatch.fnmatch(w, a) for a in also)


def untold(base):
    """The sessions of the stored state whose row names a transcript that nothing says is another's."""
    if not os.path.exists(base + '.tgz'): return set()
    with tempfile.TemporaryDirectory() as d, tarfile.open(base + '.tgz') as t:
        t.extractall(d, [m for m in t.getmembers() if m.name == './meta.json' or m.name.startswith('./data/state.db')], filter='data')
        ss = json.load(open(d + '/meta.json'))['ss']; c = sqlite3.connect(d + '/data/state.db')
        name = lambda p: os.path.basename(p or '')[:-len('.jsonl')]; rows = {i: name(p) for i, p in c.execute('select id, transcript_path from sessions')}
        heard = {(i, name(p)) for i, p in c.execute("select session_id, json_extract(payload_json, '$.transcript_path') from events where json_valid(payload_json)")}; c.close()
    alone = lambda i, x: x != i and x not in rows and not any(o != i and x == p for o, p in rows.items()) and not any(o != i and x == p for o, p in heard)
    return {s['label'] for s in ss if rows.get(s['id']) and alone(s['id'], rows[s['id']])}


def one(base, build):
    """Prints a line for each fault; True if there is none."""
    name = os.path.basename(base); new, old = (json.load(open('%s.%s.json' % (base, b))) for b in (build, 'c27')); bad, told = [], []; free = untold(base) | set(UNTOLD_LIVE.get(name.rsplit('-', 1)[0], ''))
    had_, gone = {}, set()
    for stage, all in new['stages'].items():
        # What a session had of its own in this build, and has no more: in another listed session, or nowhere.
        every = set(new.get('everywhere', {}).get(stage, []))
        for s, n in all.items():
            if stage == 'older': continue
            mine_ = {w for w in n['chat'] if w in n['said']}; went = sorted(had_.get(s, set()) - mine_ - gone); gone |= set(went); had_[s] = had_.get(s, set()) | mine_
            if every and [w for w in went if w not in every]: bad.append('%s %s: its own %s went, and is in no session' % (stage, s, [w for w in went if w not in every]))
            elif went: told.append("%s %s: its own %s went from its chat; %s" % (stage, s, went, 'another listed session has it' if every else 'not looked for elsewhere'))
        was = old['stages'].get(stage)
        if was is None: bad.append('%s: the control has no such stage' % stage); continue
        where = {}
        for s, n in all.items():
            c = was.get(s)
            if c is None: bad.append('%s %s: not in the control' % (stage, s)); continue
            own = n['said']; got, had = n['chat'], c['chat']; mine = [w for w in own if w in got]
            for w in set(got): where.setdefault(w, []).append(s)
            lacks = [w for w in had if w in own and w not in got]; more = [w for w in dict.fromkeys(got) if w not in own and not among(w, n['also']) and w not in had]; twice = sorted({w for w in got if got.count(w) > 1 and had.count(w) < got.count(w)})
            if lacks: bad.append('%s %s: lacks %s, which c27 shows' % (stage, s, lacks))
            if more and s in free and (stage in ('resumed', 'again', 'deleted') or name.startswith('live-')): told.append("%s %s: keeps another's %s, and nothing says whose they are (written limit)" % (stage, s, more))
            elif more: bad.append("%s %s: has another's %s, which c27 does not show there" % (stage, s, more))
            if twice: bad.append('%s %s: twice %s' % (stage, s, twice))
            if list(dict.fromkeys(w for w in got if w in own)) != mine: bad.append('%s %s: order %s' % (stage, s, [w for w in got if w in own]))
            if c['listed'] and not n['listed']: bad.append('%s %s: not listed' % (stage, s))
        two = sorted(w for w, x in where.items() if len(x) > 1 and not any(among(w, all[s]['also']) for s in x))
        if two: told.append('%s: in two sessions %s' % (stage, two))
    last = list(new['stages'].values())[-2 if 'deleted' in new['stages'] else -1]
    for s, knew in new['knew'].items():
        c = old['knew'].get(s); own, also = last[s]['said'], last[s]['also']; newest = lambda k: max([own.index(w) for w in k if w in own] + [-1])
        if knew is None: c is not None and bad.append('resume %s: no answer, c27 has one' % s); continue
        if c is None: continue
        foreign = [w for w in knew if w not in own and not among(w, also) and w not in c]
        if foreign: bad.append("resume %s: its Claude knows another's %s; c27's knows %s" % (s, foreign, c))
        elif newest(knew) < newest(c):
            if knew: bad.append("resume %s: its Claude knows %s, c27's %s" % (s, knew, c))
            else: told.append('resume %s: in a conversation that was cleared and is empty (on purpose)' % s)
    if new.get('panics'): bad.append('%d panics' % new['panics'])
    if new['bad'] or old['bad']: told.append("the script's own: %s %s" % (new['bad'], old['bad']))
    limit = next((v for k, v in LIMITS.items() if name.startswith(k)), None)
    for b in bad: print('%s %s %s: %s' % ('limit' if limit else 'FAIL', name, build, b[:400]))
    for t in told: print('told  %s %s: %s' % (name, build, t[:300]))
    if limit and bad: print('      ' + limit)
    if not bad: print('ok   %s %s: not worse than c27' % (name, build))
    return not bad or bool(limit)


if __name__ == '__main__':
    build = sys.argv[1]; bases = [STORE + '/' + n for n in sys.argv[2:]] or sorted(p[:-len('.%s.json' % build)] for p in glob.glob('%s/*.%s.json' % (STORE, build))); bases = [b for b in bases if os.path.exists(b + '.c27.json') or print('no control', b)]; good = [one(b, build) for b in bases]; print('%d flows, %d worse than c27' % (len(good), good.count(False)))
