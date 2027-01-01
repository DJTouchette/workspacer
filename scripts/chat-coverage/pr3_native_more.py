#!/usr/bin/env python3
"""The rest of what the native app does with a chat, in one that was read anew
from the provider's file whose files are then gone: the changes of a turn, a
board, a quote, an @ mention of it, find, a jump from a search hit far up, a
handoff; the same in a live one before. Plus History open over a kill.
  pr3_native_more.py <claude|codex>"""
import sys
from pr3_apps_same import *
from rig import HERE


def call(tool, **args): return 'CALL %s %s' % (tool, json.dumps(args))


def parts(app, phase, id, other):
    tag = lambda w: 'pr3-more-%s-%s-%s' % (p, re.sub(r'\W', '-', phase), w)
    def open_(): app.keys('Escape', 'Escape', 'g c'); app.row(row(p), 20); time.sleep(1)
    def end(): app.x('mousemove', 780, 450, 'click', '--repeat', 120, '--delay', 4, 5); time.sleep(0.8)
    open_(); end(); s = app.text(tag('end'), app.CHAT)
    app.keys('ctrl+f'); app.type('Fruit board', 1.5); app.keys('Return', pause=1.2); app.keys('Escape'); b = app.text(tag('board-card'), app.CHAT)
    check(p, phase, 'board card', 'Fruit board' in b, b) if p == 'codex' else None
    check(p, phase, "the turn's changes card", bool(re.search(r'1 ?file changed', s)), s)
    at = app.find('Fruit board', -1, app.CHAT)
    if at:
        hit = [(x, y) for t, x, y, _ in app.words(None, app.CHAT) if t.strip('.') == 'Open' and abs(y - at[1]) < 60]
        app.click(*(hit[0] if hit else at)); time.sleep(2.5); s = app.text(tag('board')); check(p, phase, 'the board opens', 'Plum' in s, s[-700:])
        app.keys('Escape', 'Escape'); app.keys('ctrl+shift+b', pause=1)
        if 'Plum' in app.text(): app.keys('ctrl+shift+b', pause=1)
    open_(); end(); at = next(((x + 30, y) for t, x, y in app.lines(None, app.CHAT) if t.startswith('Selected words')), None)
    if at:
        x, y = at; app.x('mousemove', x - 30, y); app.x('mousedown', 1); [(app.x('mousemove', x - 30 + 20 * n, y), time.sleep(0.1)) for n in range(1, 10)]; app.x('mouseup', 1); time.sleep(1); app.shot(tag('pick'))
        try: app.press('Quote', area=app.CHAT)
        except RuntimeError: print('      no Quote button; r instead'); app.keys('r')
        time.sleep(0.5); app.type('SAY quoted %s' % phase.replace(' ', '')); app.keys('ctrl+Return', pause=1.5)
        rig.has(id, 'quoted ' + phase.replace(' ', ''), 40); rig.settled(id); time.sleep(1); end(); s = app.text(tag('quote'), app.CHAT); last = [str(t) for k, t in rig.chat(id) if k == 'user_message'][-1]
        check(p, phase, 'a quote is sent with the message', 'words' in last, last); print('      sent as:', repr(last)[:200])
    else: check(p, phase, 'a quote is sent with the message', False, 'text not found')
    app.keys('Escape', 'Escape', 'ctrl+f'); app.type('oops-fig', 1.5); app.keys('Return', pause=1.2); s = app.text(tag('find'), app.CHAT); app.keys('Escape')
    check(p, phase, 'find goes to a place far up', bool(re.search(r'\d ?of ?\d', s)) and 'answer-2-kiwi' in s.replace(' ', ''), s)
    open_(); app.keys('Escape', 'ctrl+k'); app.type('reasoned-olive', 3); s = app.text(tag('search')); app.keys('Return', pause=2.5); j = app.text(tag('jump'), app.CHAT); app.keys('Escape', 'Escape')
    check(p, phase, 'search hit jumps to its place', 'question-3-mango' in j.replace(' ', ''), s + '\n==\n' + j)
    # In another chat: what is its agent told of this one, and can it read it?
    app.keys('Escape', 'g c'); app.row('talker'); app.keys('Escape', 'i'); app.type('@row-', 1.5); s = app.text(tag('mention'), app.CHAT); app.keys('Return', pause=0.6); app.type(' SAY mentioned ' + phase.replace(' ', '')); app.keys('ctrl+Return', pause=2)
    rig.settled(other); time.sleep(1); last = [str(t) for k, t in rig.chat(other) if k == 'user_message'][-1]; check(p, phase, '@ names the chat to an agent', id in last or id[:8] in last, last[:400])
    err, said = rig.mcp_call('get_conversation', {'sessionId': id}); check(p, phase, 'and get_conversation has it', not err and 'answer-9-kiwi' in said, said[:300])


def main():
    board = call('publish_board', title='Fruit board', kind='report', summary='All fruit', html='<h2>Fruit</h2><p>Plum.</p>')
    id = build(('question-8-mango\n%sSAY answer-8-kiwi' % ('' if p == 'claude' else board + '\n'), 'answer-8-kiwi'))  # Claude looks the tool up first
    turn(id, 'question-10-mango\nTOOL echo plum > fruit.txt\nSAY Selected words of fruit', 'Selected words')
    other = named(rig, 'codex', 'SAY talking', name='talker'); rig.has(other, 'talking'); rig.settled(other)
    app = Native(rig); app.start()
    try:
        parts(app, 'running', id, other)
        app.keys('Escape', 'Escape', 'g h', pause=1.5); print('   history:', [l for l in app.text(None, app.CHAT).splitlines() if re.search('saved|transcript|again|earlier', l)])
        rig.end(id); time.sleep(1); rig.stop(); lose(*OURS); up(rig); time.sleep(3)
        for s in (0, 8, 15): time.sleep(s); print('   history left open, chats.db anew, +%d s:' % s, [l for l in app.text('pr3-more-%s-history-%d' % (p, s), app.CHAT).splitlines() if re.search('saved|transcript|again|earlier|Saving', l)], rig.bus('sessions.chatImport', {}))
        rig.stop(); lose(*THEIRS); up(rig); time.sleep(4); app.quit(); app.launch(); rig.settled(other); parts(app, 'files gone', id, other)
    finally: app.close(); done(rig, 'pr3_native_more')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
