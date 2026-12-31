#!/usr/bin/env python3
"""Codex in a terminal: why its first answer can be missing from the chat.
Joins Codex's app-server the way the engine does and prints what comes when.
What was said before the join is only in the answer to thread/resume, and a
message that began before it comes once more, whole, as item/completed: the
engine uses neither (codex/tui.rs, codex/translate.rs)."""
import threading
from rig import *


def tap(rig, seconds=14):
    began, url = time.time(), None
    while not url and time.time() - began < 8:
        args = subprocess.run(['ps', '-eo', 'args'], capture_output=True, text=True).stdout.split()
        url = next((b for a, b in zip(args, args[1:]) if a == '--remote' and b.startswith('ws')), None); time.sleep(.02)
    with connect(url) as ws:
        def send(**k): ws.send(json.dumps(dict(jsonrpc='2.0', **k)))
        send(id=1, method='initialize', params={'clientInfo': {'name': 'tap', 'version': '1'}, 'capabilities': {'experimentalApi': True}}); send(method='initialized')
        thread, joined, asked = None, False, 0
        while time.time() - began < seconds:
            if not joined and time.time() - asked > .3:   # as often as the engine asks
                asked = time.time()
                send(id=2, method='thread/resume', params={'threadId': thread}) if thread else send(id=100, method='thread/loaded/list', params={})
            try: got = json.loads(ws.recv(timeout=.3))
            except TimeoutError: continue
            now, params = '%5.2f s' % (time.time() - began), got.get('params') or {}
            if got.get('id') == 100: thread = (got['result']['data'] or [None])[0]
            elif got.get('id') == 2 and 'result' in got:
                joined = True; print(now, 'joined; so far:', [[i['type'] for i in t['items']] + [t['status']] for t in got['result']['thread'].get('turns', [])])
            elif got.get('method', '').startswith(('item/', 'turn/')): print(now, got['method'], (params.get('item') or {}).get('type') or '')


if __name__ == '__main__':
    rig = Rig('codex-join')
    try:
        rig.start(); listen = threading.Thread(target=tap, args=(rig,)); listen.start()
        id = rig.launch('codex', 'q1\nTOOL echo $((1000+1))-ran\nSLOW 3\nSAY a1', transport='pty'); listen.join()
        print('the chat has', [kind for kind, _ in rig.chat(id)], '| the row says', rig.row(id).get('mode'))
    finally: rig.close()
