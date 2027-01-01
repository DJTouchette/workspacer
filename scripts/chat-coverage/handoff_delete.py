#!/usr/bin/env python3
"""Delete from History: the chat, its search hits, briefs and rows go, the
provider's own files stay, the id can be used again.   handoff_delete.py <provider>"""
import sqlite3, sys
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('handoff-delete-' + provider); rig.who = provider
SECRET = 'secret-%s-mango'


def ask(n): return 'ask-%d-mango %s\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, SECRET % n, n, n)
def rows(name, sql, *a):
    c = sqlite3.connect('file:%s/data/%s?mode=ro' % (rig.root, name), uri=True)
    try: return c.execute(sql, a).fetchall()
    finally: c.close()
def bytes_in(word, *names):
    """Files of Workspacer's own that still have the word."""
    out = []
    for top in (rig.root + '/data', rig.config, rig.home + '/.workspacer'):
        for d, _, fs in os.walk(top):
            for f in fs:
                p = d + '/' + f
                try:
                    if word.encode() in open(p, 'rb').read(): out.append(p.replace(rig.root, ''))
                except OSError: pass
    return out
def own_files():
    return sorted(p for o in OWN[provider] for q in glob.glob(rig.home + '/' + o) for p in ([q] if os.path.isfile(q) else [d + '/' + f for d, _, fs in os.walk(q) for f in fs]) if SECRET[:7].encode() in open(p, 'rb').read())


def gone(id, n, other):
    c, w = rig.check, SECRET % n
    c('chat', lambda: (rig.http('GET', '/sessions/%s/conversation' % id)[0] == 404 or not rig.items(id), rig.http('GET', '/sessions/%s/conversation' % id)))
    c('sessions.conversation', lambda: (w not in json.dumps(rig.tried(lambda: rig.bus('sessions.conversation', {'sessionId': id}))), rig.tried(lambda: rig.bus('sessions.conversation', {'sessionId': id}))))
    c('sessions.transcript', lambda: (w not in json.dumps(rig.tried(lambda: rig.bus('sessions.transcript', {'sessionId': id}))), rig.tried(lambda: rig.bus('sessions.transcript', {'sessionId': id}))))
    c('search', lambda: (id not in json.dumps(rig.bus('sessions.search', {'query': w})), rig.bus('sessions.search', {'query': w})))
    for m, p in (('sessions.history', {}), ('sessions.recent', {}), ('sessions.forDirectory', {'cwd': rig.project}), ('sessions.snapshots', {}), ('sessions.outside', {})):
        c(m, lambda: (id not in json.dumps(rig.bus(m, p)), [r for r in json.dumps(rig.bus(m, p)).split('{') if id in r]))
    c('no brief left', lambda: (not [p for p in glob.glob(rig.home + '/.workspacer/handoffs/*') if w in open(p).read()], glob.glob(rig.home + '/.workspacer/handoffs/*')))
    c('chats.db: no rows', lambda: (not rows('chats.db', 'select 1 from chats where session_id = ?', id) and not rows('chats.db', 'select 1 from items where body like ?', '%' + w + '%'), 'rows there'))
    c('state.db: no row', lambda: (not rows('state.db', 'select 1 from sessions where id = ?', id), 'row there'))
    time.sleep(1.5); left = bytes_in(w); c('its words are in no file of Workspacer', lambda: (not left, left))
    c('hand-off is refused', lambda: (rig.tried(lambda: rig.bus('launch.handoffBrief', {'sessionId': id})).get('ok') is False, rig.tried(lambda: rig.bus('launch.handoffBrief', {'sessionId': id}))) if isinstance(rig.tried(lambda: rig.bus('launch.handoffBrief', {'sessionId': id})), dict) else (True, ''))
    c('the other chat is untouched', lambda: (len(rig.items(other)) >= 4 and other in json.dumps(rig.bus('sessions.history', {})), rig.chat(other)[-2:]))


def main():
    c = rig.check; rig.start(); rig.phase = 'setup'
    id, keep = rig.launch(provider, ask(1)), rig.launch(provider, ask(2))
    for i, n in ((id, 1), (keep, 2)): c('turn', lambda: (rig.has(i, 'said-%d-kiwi' % n), rig.chat(i))); rig.settled(i)
    for m in ('launch.handoffBrief', 'launch.handoffAgentBrief', 'launch.handoffSummaryBrief'): rig.brief(id, m)
    rig.settled(id); rig.tell('delete while it runs', rig.tried(lambda: rig.bus('sessions.forget', {'sessionId': id})))
    c('running: refused, chat kept', lambda: (len(rig.items(id)) >= 4, rig.chat(id)))
    rig.end(id); time.sleep(1); was = own_files(); rig.tell('own files', was)
    r = rig.tried(lambda: rig.bus('sessions.forget', {'sessionId': id})); rig.tell('delete', r)
    c('delete', lambda: (isinstance(r, dict) and r.get('ok') is not False, r))
    rig.phase = 'deleted'; gone(id, 1, keep)
    c("the provider's own files are untouched", lambda: (own_files() == was, [len(was), len(own_files())]))
    rig.phase = 'deleted, killed+up'; rig.restart(); rig.settled(keep); gone(id, 1, keep)
    # The id again: a new chat, without the old one.
    rig.phase = 'id again'; at = len(rig.requests())
    r = rig.tried(lambda: rig.http('POST', '/sessions/spawn-managed', dict(provider='acp' if provider == 'mine' else provider, cwd=rig.project, session_id=id, first_message=ask(3), yolo=True, transport='stream',
        bin={'antigravity': rig.root + '/bin/agy', 'acp': CLIS + '/opencode', 'mine': HERE + '/handoff_agent.py'}.get(provider, '%s/%s' % (CLIS, provider)),
        **({'acp_agent': {'acp': 'oc', 'mine': 'mine'}[provider], 'extra_args': ['acp']} if provider in ('acp', 'mine') else {}))))
    rig.tell('engine spawn under the id', r)
    if c('starts', lambda: (rig.has(id, 'said-3-kiwi', 30), [r, rig.chat(id)])):
        rig.settled(id); c('a new chat, nothing of the old', lambda: (SECRET % 1 not in json.dumps(rig.items(id)) and SECRET % 3 in json.dumps(rig.items(id)), rig.chat(id)))
        rig.restart(); rig.settled(id); c('also after a restart', lambda: (SECRET % 1 not in json.dumps(rig.items(id)) and SECRET % 3 in json.dumps(rig.items(id)), rig.chat(id)))
        rig.end(id); time.sleep(1); rig.kill(); 
        # Deleted by an engine that is killed at once.
        rig.start(); rig.phase = 'delete, kill -9'; rig.tried(lambda: rig.bus('sessions.forget', {'sessionId': id})); rig.restart(); gone(id, 3, keep)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
