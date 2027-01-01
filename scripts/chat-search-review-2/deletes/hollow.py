#!/usr/bin/env python3
"""Rows of the index deleted by hand, all or some: does a search miss without a word?   hollow.py ENGINE HOME"""
from breaklib import *
CASES = {
 'search_index all rows': 'DELETE FROM search_index',
 'search_index all but one row': 'DELETE FROM search_index WHERE rowid_ IS NULL',
 'search_index rows of one chat': 'DELETE FROM search_index WHERE chat=:c',
 'search_index one part of a chat': 'DELETE FROM search_index WHERE chat=:c AND first=(SELECT MIN(first) FROM search_parts WHERE chat=:c)',
 'search_parts all rows': 'DELETE FROM search_parts',
 'search_parts of one chat': 'DELETE FROM search_parts WHERE chat=:c',
 'search_chats all rows': 'DELETE FROM search_chats',
 'search_chats of one chat': 'DELETE FROM search_chats WHERE chat=:c',
 'all three tables': 'DELETE FROM search_index; DELETE FROM search_parts; DELETE FROM search_chats',
}
def main():
    engine, base = sys.argv[1:]
    for case, sql in CASES.items():
        home = os.path.abspath(base) + '-hol%d' % os.getpid(); env = copy(base, home); n = 7; sid = sid_of(home, n)
        c = sqlite3.connect(home + '/data/chats.db'); chat = c.execute("SELECT rowid FROM chats WHERE session_id=? AND agent_id=''", (sid,)).fetchone()[0]
        if 'all but one' in case: c.execute('DELETE FROM search_index WHERE NOT (chat=1 AND first=(SELECT MIN(first) FROM search_index WHERE chat=1) AND pair=(SELECT MIN(pair) FROM search_index WHERE chat=1))')
        else:
            for s in sql.split(';'): c.execute(s, {'c': chat} if ':c' in s else {})
        c.commit(); c.close(); ns = [1, 7, 50, 100, 200]; out = []
        for start in (1, 2):
            e = Engine(engine, home, env); at = [(found(e, 'needle%d' % k)['hits'], found(e, 'needle%d' % k)['incomplete'] and 'incomplete') for k in ns]; time.sleep(8)
            out.append(dict(at_once=at, after_8_s=[(found(e, 'needle%d' % k)['hits'], found(e, 'needle%d' % k)['incomplete'] and 'incomplete') for k in ns], said=e.raw('/health')[1].get('x-workspacer-chats'), log=logged(home, 2))); e.stop()
        say(case=case, chats_looked_for=ns, damaged_chat=7, starts=out); shutil.rmtree(home)
main()
