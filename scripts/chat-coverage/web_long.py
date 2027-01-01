#!/usr/bin/env python3
"""A chat of several hundred items: older pages, the pill that steps through
your messages, a search hit far back, and the same over a restart.
web_long.py <provider> [turns] [tools a turn]"""
from web_lib import *

provider = sys.argv[1]
turns, tools = map(int, sys.argv[2:4]) if len(sys.argv) > 3 else (60, 5) if provider == 'antigravity' else (8, 40)
rig = WebRig('web-long-' + provider); out = Results('long-' + provider)
c = lambda phase, what, run: out.check(provider, phase, what, run)
def text(n): return 'question-%d-mango\n%s\nSAY answer-%d-kiwi' % (n, '\n'.join('TOOL echo $((%d*1000+%d))-lime' % (n, i) for i in range(tools)), n)


def reads(phase, id, b):
    n = Next(b, 'n-' + phase); n.chat(id); n.shows('answer-%d-kiwi' % turns, 20, '[data-tx]')
    held = len(re.findall(r'question-(\d+)-mango', n.tx()))
    c(phase, 'opens on a part', lambda: (held <= turns, held))
    n.pull_older()
    c(phase, 'scrolled up: every message once', lambda: whole(n.tx(), turns))
    def lots():
        n.eval("document.querySelectorAll('.workrow[aria-expanded=false]').forEach((b) => b.click())"); time.sleep(1)
        rows = n.eval("return document.querySelectorAll('.toolrow').length"); return rows == turns * tools, '%s of %s tool calls' % (rows, turns * tools)
    c(phase, 'scrolled up: every tool call once', lots)
    n.shot('%s-long-%s-top' % (provider, phase)); n.close()

    n = Next(b, 'nav-' + phase); n.chat(id); n.shows('answer-%d-kiwi' % turns, 20, '[data-tx]')
    def step():
        seen = []
        for i in range(turns + 3):
            if n.eval("const u = document.querySelector('.turnnav [data-up]'); return !u || u.getAttribute('aria-disabled') === 'true'"): 
                if not n.eval("return !!document.querySelector('.turnnav .spinner, .turnnav .spinning')"): break
            n.eval("document.querySelector('.turnnav [data-up]').click()")
            n.wait("return !document.querySelector('.turnnav .spinner, .turnnav .spinning')", 15); time.sleep(0.15)
            seen.append(n.eval("const t = document.querySelector('[data-scroll]').getBoundingClientRect().top; const e = [...document.querySelectorAll('.you')].find((x) => x.classList.contains('found') || x.closest('.found') || x.querySelector('.found')); return e ? (/question-(\\d+)/.exec(e.innerText) || [])[1] : null"))
        return seen
    seen = step(); at = [int(x) for x in seen if x]
    c(phase, 'pill: back through every message', lambda: (at == list(range(at[0], 0, -1)) and at[0] >= turns - 1 if at else False, seen))
    label = n.text('.turnnav [data-all]'); c(phase, 'pill: says where', lambda: (label.strip() == '1 of %d' % turns, label))
    n.eval("document.querySelector('.turnnav [data-all]').click()"); time.sleep(0.5)
    c(phase, 'pill: list of all messages', lambda: (n.eval("return document.querySelectorAll('.asks [data-i]').length") == turns, n.text('.asks')[:300]))
    n.shot('%s-long-%s-list' % (provider, phase)); n.close()

    n = Next(b, 'hit-' + phase); n.hash('#/history'); time.sleep(0.5); n.fill('input[type=search]', 'answer-1-kiwi')
    c(phase, 'search: hit in the first message', lambda: (bool(n.wait('return !!document.querySelector("[data-hit]")', 20)), n.text()[-300:]))
    def landed():
        n.eval("const h = [...document.querySelectorAll('[data-hit]')]; h[h.length - 1].click()")
        return bool(n.wait('''const s = document.querySelector('[data-scroll]'); if (!s) return false; const r = s.getBoundingClientRect();
          return [...document.querySelectorAll('[data-tx] > *')].some((e) => { const b = e.getBoundingClientRect(); return e.innerText.includes('-1-') && b.bottom > r.top + 40 && b.top < r.bottom - 40; })''', 25)), 'not on screen: ' + n.tx()[:300]
    c(phase, 'search: opens at it', landed)
    time.sleep(0.5); n.shot('%s-long-%s-hit' % (provider, phase)); n.close()

    o = Old(b, 'o-' + phase); o.chat(id); o.shows('answer-%d-kiwi' % turns)
    def old():
        for _ in range(12):
            if not o.eval("const x = [...document.querySelectorAll('button')].find((e) => /earlier/i.test(e.innerText)); if (x) x.click(); return !!x"): break
            time.sleep(1.2)
        return whole(o.text(), turns)
    c(phase, 'm: load earlier until the first', old); o.close()
    r = Remote(b, 'r-' + phase); r.wait('return !!document.querySelector(".card")'); r.click('.card .cwd'); r.shows('answer-%d-kiwi' % turns)
    def remote():
        for _ in range(30):
            if not r.eval("const x = document.querySelector('[data-earlier]'); if (x) x.click(); return !!x"): break
            time.sleep(0.3)
        return whole(r.text('#msgs'), turns)
    c(phase, 'remote: show earlier until the first', remote); r.close()


def main():
    rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}})
    id = rig.launch(provider, text(1))
    for n in range(1, turns + 1):
        if n > 1: rig.say(id, text(n))
        if not rig.has(id, 'answer-%d-kiwi' % n, 120): print('no answer', n, rig.chat(id)[-3:])
        rig.settled(id)
    print('items', len(rig.items(id)), flush=True)
    b = Browser(rig); reads('running', id, b)
    rig.kill(); rig.start(); rig.settled(id); reads('killed+up', id, b)
    rig.end(id); time.sleep(1); reads('stopped', id, b)
    out.save()


if __name__ == '__main__':
    try: main()
    finally: rig.close()
