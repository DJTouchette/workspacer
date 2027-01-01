#!/usr/bin/env python3
"""/m and /remote while a message to an ended chat waits for its resume: what
is typed meanwhile, and what a refused message leaves. The pages' own
`launch.spawn` is held back in the browser.   review_pages.py"""
from web_lib import *
import review_lib
from review_lib import check
provider = 'antigravity'
rig = WebRig('review-pages')
# Every launch.spawn the page sends waits `slow` ms, or is refused.
INIT = '''window.cov = {slow: 0, refuse: false, spawns: 0, sends: 0};
const real = WebSocket.prototype.send;
WebSocket.prototype.send = function (d) {
  const m = typeof d === 'string' ? JSON.parse(d) : {};
  if (m.method === 'launch.spawn') {
    window.cov.spawns++;
    if (window.cov.refuse) { setTimeout(() => this.dispatchEvent(new MessageEvent('message', {data: JSON.stringify({op: 'error', id: m.id, error: 'made to fail'})})), window.cov.slow); return; }
    setTimeout(() => real.call(this, d), window.cov.slow); return;
  }
  if (/sendMessage$/.test(m.method || '')) window.cov.sends++;
  return real.call(this, d); };'''


def ended(word):
    id = rig.launch(provider, 'SAY ' + word); rig.has(id, word); rig.settled(id); rig.end(id); return id


def main():
    rig.start(); b = Browser(rig)
    a, other = ended('alpha-word'), rig.launch(provider, 'SAY beta-word'); rig.has(other, 'beta-word'); rig.settled(other)
    m = Old(b, init=INIT); m.chat(a); m.wait('return !!document.querySelector("#msg")', 10)
    sel, button = '#msg', ['send']
    def go(id, word):
        """By hand, in the same page: back to the list, then that row."""
        m.click('#backBtn'); time.sleep(0.7)
        hit = m.eval('const r = [...document.querySelectorAll("[data-open]")].find(e => e.dataset.open === arg); if (r) r.click(); return !!r', id); time.sleep(0.8); return hit
    m.eval('window.cov.slow = 5000'); m.fill(sel, 'SAY resumed-word'); m.click('#' + button[-1])
    time.sleep(1); print('went to the other chat', go(other, 'beta'), m.text()[:80].replace('\n', ' / ')); m.fill(sel, 'a draft for the other chat')
    rig.has(a, 'resumed-word', 30); time.sleep(1.5)
    left = m.eval('return document.querySelector(arg).value', sel); m.shot('review-m-draft')
    check('/m: a draft in another chat outlives the resume', left == 'a draft for the other chat', repr(left))
    check('/m: the message was sent once', str(rig.chat(a)).count('SAY resumed-word') == 1, rig.chat(a))

    c = ended('gamma-word'); r = Remote(b, init=INIT); r.eval('window.cov.refuse = true; window.cov.slow = 1500')
    def only(id):   # the one card on the page is the one meant
        for x in rig.bus('sessions.snapshots', {}):
            rig.bus('sessionArchive.set', {'sessionId': x['sessionId'], 'archived': x['sessionId'] != id})
        time.sleep(0.8)
    def openr(id): r.wait('return document.querySelectorAll(".card").length === 1', 10); r.click('.card .cwd'); time.sleep(0.8)
    only(c); openr(c)
    r.wait('return !!document.querySelector("#chatInput")', 5)
    for w in ('one-text', 'two-text'): r.fill('#chatInput', w); r.click('#chatSend'); time.sleep(0.2)
    r.click('#back'); time.sleep(3)
    openr(c); time.sleep(0.8)
    left = r.eval('const e = document.querySelector("#chatInput"); return e && e.value'); r.shot('review-remote-unsent')
    check('/remote: two refused messages are both there again', left and 'one-text' in left and 'two-text' in left, repr(left)); print('launches', r.eval('return window.cov'))
    # Both taken: how many starts, and is each there once?
    d = ended('delta-word'); r.eval('window.cov = {slow: 1500, refuse: false, spawns: 0, sends: 0}'); r.click('#back'); time.sleep(0.8)
    only(d); openr(d); r.wait('return !!document.querySelector("#chatInput")', 5)
    for w in ('SAY three-text', 'SAY four-text'): r.fill('#chatInput', w); r.click('#chatSend'); time.sleep(0.2)
    rig.has(d, 'three-text', 20); rig.has(d, 'four-text', 20); time.sleep(3); chat = rig.chat(d); left = r.eval('const e = document.querySelector("#chatInput"); return e && e.value')
    check('/remote: two quick messages to an ended chat both get there once', [sum(w in str(t) for k, t in chat if k == 'user_message') for w in ('three-text', 'four-text')] == [1, 1], (chat, 'box', left, r.eval('return window.cov'))); r.shot('review-remote-two')
    b.close()


if __name__ == '__main__':
    try: main()
    finally: rig.close()
