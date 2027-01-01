#!/usr/bin/env python3
"""One chat with every kind of item, compared item by item: live, after
kill -9, stopped, with a new engine, with the provider's files deleted, and
imported anew from those files (chats.db removed).
   pr3_shapes.py claude|codex [transport]"""
import difflib, sqlite3, sys
from agents_lib import *

provider = sys.argv[1]; transport = sys.argv[2] if len(sys.argv) > 2 else None
rig = AgentsRig('pr3-shapes-' + '-'.join(sys.argv[1:]))
DROP = ('seq', 'ts', 'timestamp', 'at', 'id', 'time')


def flat(id):
    s, r = rig.http('GET', '/sessions/%s/conversation' % id)
    return [json.dumps({k: v for k, v in i.items() if k not in DROP}, sort_keys=True, ensure_ascii=False) for i in r['items']] if s == 200 else ['HTTP %s %s' % (s, r)]


def full(id): return rig.http('GET', '/sessions/%s/conversation' % id)[1].get('items')


def compare(name, was, now):
    d = [l for l in difflib.unified_diff(was, now, 'live', name, n=0, lineterm='') if not l.startswith(('---', '+++', '@@'))]
    print('%-4s %s: %d items, %d lines differ' % ('FAIL' if d else 'ok', name, len(now), len(d)), flush=True)
    for l in d[:40]: print('      ' + l[:700])


def main():
    rig.start()
    edit = ("TOOL apply_patch <<'EOF'\\n*** Begin Patch\\n*** Add File: new.txt\\n+hello\\n*** End Patch\\nEOF" if provider == 'codex' else
            'CALL Write {"file_path": "%s/new.txt", "content": "hello\\n"}\nCALL Edit {"file_path": "%s/new.txt", "old_string": "hello", "new_string": "bye"}' % (rig.project, rig.project))
    if provider == 'codex': open(rig.project + '/p.sh', 'w').write("apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: new.txt\n+hello\n*** End Patch\nEOF\n"); edit = 'TOOL bash p.sh'
    id = rig.launch(provider, 'first ö <b>tag</b>\n\n  indented `code`\nTHINK hmm-reason\nTOOL echo ok-1\nTOOL echo bad; echo err >&2; exit 3\nTOOL printf "a\\nb\\n\\n"\nSAY done-one', **({'transport': transport} if transport else {}))
    def turn(text, mark, wait=40):
        rig.settled(id); rig.say(id, text + '\nSAY ' + mark); print('    ', mark, rig.has(id, mark, wait), flush=True); rig.settled(id)
    print('     one', rig.has(id, 'done-one'))
    turn(edit, 'done-two')
    turn('TOOL seq 1 30000\nTOOL no-such-command-x\nTOOL true', 'done-three')
    if provider == 'claude': turn('CALL Read {"file_path": "/nope"}\nCALL TodoWrite {"todos":[{"content":"c","status":"pending","activeForm":"a"}]}', 'done-four')
    else: turn('CALL update_plan {"plan":[{"step":"look","status":"in_progress"},{"step":"go","status":"pending"}]}', 'done-four')
    rig.say(id, 'cut me\nSLOW 15\nSAY ' + ' '.join('cut%d' % n for n in range(30))); time.sleep(5)
    try: print('     interrupt', rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}))
    except Refused as e: print('     interrupt refused', e)
    time.sleep(2); rig.settled(id)
    turn('TOOL sleep 1; echo after', 'done-five')
    rig.settled(id); print('     compact', rig.http('POST', '/sessions/%s/compact' % id, {})); time.sleep(4); rig.settled(id)
    turn('after compaction', 'done-six')
    time.sleep(2)
    live = flat(id); json.dump(full(id), open(rig.root + '/live.json', 'w'), indent=1, ensure_ascii=False)
    for l in live: print('     | ' + l[:330])
    rig.restart(); time.sleep(3); compare('killed+up', live, flat(id))
    turn('goes on', 'done-seven'); live = flat(id)
    rig.end(id); time.sleep(2); live2 = flat(id); compare('stopped', live, live2)
    rig.restart(); compare('stopped+up', live, flat(id))
    rig.stop(); data = rig.root + '/data'; shutil.copytree(data, rig.root + '/data-kept'); shutil.copytree(rig.home, rig.root + '/home-kept', symlinks=True)
    for own in ('.claude/projects', '.codex/sessions', '.codex/archived_sessions'): shutil.rmtree(rig.home + '/' + own, ignore_errors=True)
    shutil.rmtree(data + '/transcripts', ignore_errors=True)
    rig.start(); compare('files gone', live, flat(id)); rig.stop()
    shutil.rmtree(rig.home); shutil.copytree(rig.root + '/home-kept', rig.home, symlinks=True); shutil.rmtree(data); shutil.copytree(rig.root + '/data-kept', data)
    for f in os.listdir(data):
        if f.startswith('chats.db') or 'chats' in f: os.remove(data + '/' + f)
    rig.start(); now = flat(id); json.dump(full(id), open(rig.root + '/imported.json', 'w'), indent=1, ensure_ascii=False); compare('imported', live, now)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
