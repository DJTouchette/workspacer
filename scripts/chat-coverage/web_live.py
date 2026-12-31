#!/usr/bin/env python3
"""A slow answer on the open pages: it grows, a page opened in the middle of it
has all of it, and an engine killed in the middle of it neither loses nor
doubles a word. web_live.py <provider>"""
from web_lib import *

provider = sys.argv[1]
rig = WebRig('web-live-' + provider); with_plugin(rig)
out = Results('live-' + provider)
c = lambda phase, what, run: out.check(provider, phase, what, run)
N = 40
def slow(tag, secs): return 'question-%s-mango\nSLOW %d\nSAY %s end-%s-fig' % (tag, secs, ' '.join('%s%02d' % (tag, i) for i in range(N)), tag)


def words(text, tag):
    """How often each word of the answer is in `text`, less the question's own."""
    said = text.split('SAY ' + tag, 1)
    rest = said[1].split('end-%s-fig' % tag, 1)[1] if len(said) > 1 and 'end-%s-fig' % tag in said[1] else ''
    return [rest.count('%s%02d' % (tag, i)) for i in range(N)]


def complete(text, tag):
    n = words(text, tag); return set(n) == {1}, 'words missing %s, doubled %s' % ([i for i, x in enumerate(n) if not x], [i for i, x in enumerate(n) if x > 1])


def main():
    rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}})
    b = Browser(rig)
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    n = Next(b, 'a'); n.chat(id); o = Old(b, 'o'); o.chat(id); r = Remote(b, 'r'); r.wait('return !!document.querySelector(".card")'); r.click('.card .cwd')
    p = plugin_page(b, session=id); p.shows('answer-1-kiwi', 15, '#chat')
    texts = {'next': n.tx, 'm': o.text, 'remote': lambda: r.text('#msgs'), 'timeline': lambda: p.text('#chat')}

    n.send(slow('aa', 12)); grown = []; start = time.time()
    while time.time() - start < 11: grown.append(sum(words(n.tx(), 'aa'))); time.sleep(0.5)
    n.shot(provider + '-live-next')
    c('running', 'next: the answer grows', lambda: (len(set(grown)) > 4 and grown == sorted(grown) and max(grown) <= N, grown))
    rig.has(id, 'end-aa-fig'); rig.settled(id); time.sleep(4)
    for name, text in texts.items(): c('running', name + ': whole answer, no word twice', lambda: complete(text(), 'aa'))

    def took():
        t = n.tx().split('end-aa-fig')[-1]; m = re.search(r'Took (?:(\d+)m )?(\d+)s', t); return bool(m) and int(m[2]) + 60 * int(m[1] or 0) >= 10, 'a 12 s answer: %r' % t[:80]
    c('running', 'next: says how long the turn took', took)

    n.send(slow('bb', 14)); time.sleep(6)
    n2 = Next(b, 'b'); n2.chat(id); time.sleep(1); got = sum(words(n2.tx(), 'bb'))
    n2.shot(provider + '-midstream-next')
    c('running', 'next opened mid-answer: has the start', lambda: (0 < got <= N, got))
    rig.has(id, 'end-bb-fig'); rig.settled(id); time.sleep(3)
    c('running', 'next opened mid-answer: whole at the end', lambda: complete(n2.tx(), 'bb'))

    n.send(slow('cc', 16)); time.sleep(6)
    before = sum(words(n.tx(), 'cc')); rig.kill(); time.sleep(2)
    c('engine killed', 'next: keeps what it showed', lambda: (sum(words(n.tx(), 'cc')) >= before, (before, sum(words(n.tx(), 'cc')))))
    n.shot(provider + '-killed-next')
    rig.start(); done = rig.has(id, 'end-cc-fig', 90)
    c('killed mid-answer', 'the engine has the answer', lambda: (done, rig.chat(id)[-3:]))
    rig.settled(id); time.sleep(17)   # an idle chat is read again after 15 s
    for name, text in texts.items(): c('killed mid-answer', name + ' left open: whole, once', lambda: complete(text(), 'cc'))
    for name, text in texts.items(): c('killed mid-answer', name + ' left open: the turns before', lambda: whole(text(), 1) if name != 'remote' else holds(text(), 'question-1-mango'))
    n.shot(provider + '-after-kill-next'); o.shot(provider + '-after-kill-old'); p.shot(provider + '-after-kill-timeline')
    n3 = Next(b, 'd'); n3.chat(id); n3.shows('end-cc-fig')
    for tag in ('aa', 'bb', 'cc'): c('killed mid-answer', 'next opened anew: answer ' + tag, lambda: complete(n3.tx(), tag))

    # The scroll position over a restart, reading something older.
    n3.eval("const s = document.querySelector('[data-scroll]'); s.dispatchEvent(new Event('wheel')); s.scrollTop = 120; s.dispatchEvent(new Event('scroll'));"); time.sleep(0.5)
    top = "return document.querySelector('[data-scroll]').scrollTop"
    at = n3.eval(top); rig.kill(); time.sleep(1); rig.start(); rig.settled(id); time.sleep(5)
    c('killed+up', 'next: scroll position held', lambda: (abs(n3.eval(top) - at) < 30, (at, n3.eval(top))))
    # A whole turn while the page's machine is away: the agent goes on without an engine.
    n.send(slow('dd', 8)); time.sleep(3); rig.kill(); time.sleep(12); rig.start(); done = rig.has(id, 'end-dd-fig', 90); rig.settled(id); time.sleep(17)
    c('answer while down', 'the engine has the answer', lambda: (done, rig.chat(id)[-3:]))
    for name, text in texts.items(): c('answer while down', name + ' left open: whole, once', lambda: complete(text(), 'dd'))
    out.save()


if __name__ == '__main__':
    try: main()
    finally: rig.close()
