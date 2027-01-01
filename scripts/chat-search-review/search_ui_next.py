"""/m-next: a match opens at its message."""
from search_ui_lib import *; from web_lib import *
WATCH = '''new MutationObserver(ms=>ms.forEach(m=>m.addedNodes.forEach(n=>{const t=(n.textContent||"").trim(); if(t.length<190 && /Finding the|Opened at|further back|any more|Could not/.test(t)) (window.__n ||= []).push(t)}))).observe(document,{childList:true,subtree:true});window.__f=[]; new MutationObserver((ms)=>{for(const m of ms) if(m.target.classList && m.target.classList.contains('found')) { const b=m.target.getBoundingClientRect(); window.__f.push([m.target.textContent.slice(0,120), Math.round(b.top)]); }}).observe(document,{subtree:true,attributes:true,attributeFilter:['class']});'''
class N(Next):
    def search(self, q, wait=10):
        self.hash('#/'); self.wait('return !location.hash.includes("history")'); time.sleep(.1)
        self.hash('#/history?q=' + urllib.parse.quote(q)); self.wait('const e=document.querySelector("[data-found]"); return e && !/Searching/.test(e.innerText) && e.innerText', wait); time.sleep(.3)
        return self.eval('return [...document.querySelectorAll("[data-hit]")].map(e=>[e.innerText, [...e.querySelectorAll("mark")].map(m=>m.textContent)])')
    def land(self, nth=0, wait=15):
        self.eval('window.__f=[]; window.__n=[]; document.querySelectorAll("[data-hit]")[arg].click()', nth)
        t = time.time(); self.wait('return window.__f.length || (window.__n||[]).some(t=>/further back|any more|folded|Could not/.test(t))', wait)
        got = self.eval('return window.__f'); time.sleep(.2)
        return got, round(time.time() - t, 1), self.eval('return [...new Set(window.__n||[])]'), self.eval('return location.hash')
if __name__ == '__main__':
    import urllib.parse
    rig, ids = make('ui-next', cls=WebRig); b = Browser(rig)
    try:
        p = N(b, init=WATCH)
        for q, nth in [('walrustenx', 0), ('walrusfivehx', 0), ('walrusfifteenhx', 0), ('walrustwentyfivehx', 0), ('walrusthirtythreehx', 0), ('otter', 0), ('otter', 1), ('otter', 2), ('lemur reports', 0), ('lemur', 1), ('heron', 0), ('badger', 0)]:
            hits = p.search(q); print(q, nth, len(hits), hits[nth][0].replace('\n', ' | ')[:100] if len(hits) > nth else hits, hits[nth][1] if hits else '')
            print('    ->', p.land(nth), flush=True)
            if 'otter' in q: p.shot('otter%d' % nth)
        rig.restart(); time.sleep(3)
        for q in ('walrusfivehx', 'lemur reports', 'heron speaks'): print('after kill', q, len(p.search(q)), p.land(0), flush=True)
        print(p.said())
    finally: b.close(); rig.close()
