#!/usr/bin/env python3
"""A Claude chat is deleted from History: what do sessions.forDirectory and the MCP tools still say of it?   COV_BIN=... fordirectory.py [agent]"""
import sys
from rig import *
p = (sys.argv[1:] or ['claude'])[0]; rig = Rig('fordir-%d' % os.getpid())
try:
    rig.start(); id = rig.launch(p, 'firstpapaya secret\nSAY saidquince done'); time.sleep(8); rig.end(id); time.sleep(1)
    print('before', [r for r in json.dumps(rig.bus('sessions.forDirectory', {'cwd': rig.project})).split('{') if id in r][:1]); print('delete', rig.bus('sessions.forget', {'sessionId': id})); time.sleep(1)
    print('after', [r for r in json.dumps(rig.bus('sessions.forDirectory', {'cwd': rig.project})).split('{') if id in r])
    for m, q in (('sessions.outside', {}), ('sessions.history', {}), ('sessions.recent', {}), ('sessions.search', {'query': 'firstpapaya'}), ('sessions.transcript', {'sessionId': id}), ('sessions.conversation', {'sessionId': id})):
        try: print(m, id in json.dumps(rig.bus(m, q)), 'firstpapaya' in json.dumps(rig.bus(m, q)).replace('"query": "firstpapaya"', ''))
        except Exception as e: print(m, str(e)[:120])
    print('tools', [t['name'] for t in rig.mcp_call('tools/list')['result']['tools'] if 'session' in t['name'] or 'direct' in t['name']][:30])
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
