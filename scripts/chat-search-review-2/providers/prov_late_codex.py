"""S2 for Codex (real CLI): how long after its row is in the rollout is what a subagent said found, and is it said meanwhile? And a stopped
thread that goes on with `codex exec resume`. prov_late_codex.py [pty]"""
import sys as _s
tr = _s.argv[1:]; _s.argv = [_s.argv[0], 'codex']
exec(open(__import__('os').path.dirname(__import__('os').path.abspath(__file__)) + '/prov_late.py').read().split("rig = Rig(")[0].replace("int(sys.argv[2]) if len(sys.argv) > 2 else 5", "5"))
src = open(MINE + '/prov_late.py').read(); rig = Rig('latecodex' + ''.join(tr)); late = {}; exec(src[src.index('def files'):src.index('try:\n    rig.start')].replace('.claude/projects', '.codex/sessions').replace('"text": ?"%s', '(message|text)":"%s'))
try:
    rig.start(); s = rig.launch('codex', 'hello\nSAY hi', **({'transport': tr[0]} if tr else {})); rig.has(s, 'hi'); rig.settled(s)
    for r in range(5):
        L = 'abcdefghij'[r]
        rig.say(s, 'look\nCALL multi_agent_v1/spawn_agent %s\nSAY parentdone%s' % (json.dumps({'message': 'SLOW %.1f\nSAY narwhal%s' % (1 + r * .7, L)}), L)); watch('subagent', 'narwhal' + L, s, True, 15); rig.has(s, 'parentdone' + L); rig.settled(s)
    rig.end(s); time.sleep(1); f = [f for f in glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True) if 'SAY hi' in open(f).read()][0]; thread = re.search(r'[0-9a-f]{8}-[0-9a-f-]{27}$', f[:-6]).group(0)
    for r in range(5):
        L = 'abcdefghij'[r]; find(rig, 'hi'); t = threading.Thread(target=subprocess.run, args=(['codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'resume', thread, 'out\nSAY manatee' + L],), kwargs=dict(env=rig.env(), cwd=rig.project, capture_output=True, stdin=subprocess.DEVNULL)); t.start(); watch('stopped, goes on outside', 'manatee' + L, s, False); t.join()
    for c, l in late.items(): print('%-38s (s after the row, silent answers, told) %s' % (c, l))
finally: over(rig)
