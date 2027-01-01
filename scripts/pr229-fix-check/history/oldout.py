#!/usr/bin/env python3
"""What a call says it brought, live, after a restart, stopped, and from an import: with COV_CLIS an older Codex.
   oldout.py <stream|pty> [slow (a command of two seconds) | deny (a card refused) | denynote (refused with a reason)]"""
from hist_lib import *
t, what = sys.argv[1], (sys.argv[2:] or ['slow'])[0]; r = HistRig('oldout-' + what, t)
def calls(): return [(i['kind'][5:], (lambda s: s if len(s) < 130 else s[:20] + '…' + s[-100:])(str(i.get('input') or i.get('content'))) + (' ERROR' if i.get('is_error') else '')) for i in whole(r, id)[1:] if i['kind'].startswith('tool_')][2:]
try:
    r.start(); id = r.first(skipPermissions=False); print('Codex', json.loads(open(rollouts(r)[0]).readline())['payload']['cli_version'])
    if what == 'slow': r.turn(id, 'Q2 b\nTOOL echo m-2; sleep 2; echo m-two\nSAY end-2', 'end-2')
    else:
        r.say(id, 'Q2 b\nCALL exec_command ' + json.dumps({'cmd': 'echo m-esc > %s/o' % r.root, 'sandbox_permissions': 'require_escalated', 'justification': 'need it'}) + '\nSAY end-2'); r.until(lambda: r.row(id).get('pending'), 20)
        print(r.http('POST', '/sessions/%s/approve' % id, dict({'decision': 'no'}, **({'reason': 'not now'} if 'note' in what else {})))[0]); time.sleep(3); r.settled(id)
    r.turn(id, 'Q3 c\nSAY end-3', 'end-3'); live = calls(); print('live      ', live)
    r.restart(); time.sleep(2); up = calls(); print('restarted ', up); r.end(id); time.sleep(1); print('stopped   ', calls()); r.stop(); r.start(); print('up again  ', calls()); last = calls()
    if 'c27' not in rig_module.BIN: r.anew(); print('import    ', calls()); check('as an import', '' if calls() == last else '      it is not')
    if what == 'slow':
        check('live: the start of the output is there', '' if 'm-2\\n' in str(live[1:]) else '      no'); check('at the end: it is there', '' if 'm-2\\n' in str(last[1:]) else '      no')
        for x in rows(rollouts(r)[-1]):
            if 'm-two' in json.dumps(x['payload']) and (x['payload'].get('type') in ('function_call_output', 'exec_command_end', 'item_completed')) and x['payload'].get('item', {}).get('type') != 'UserMessage': print('   file', x['payload']['type'], repr(str(x['payload'].get('output') or x['payload'].get('aggregated_output') or x['payload'].get('item'))[-330:]))
    done(r)
finally: r.close()
