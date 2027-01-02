"""wks-tui: writing to a stopped chat, opened from a match or from the list; then a match taken back since the search."""
from search_r2_ui_lib import *
rig = Rig('r2ui-tui4' + ''.join(sys.argv[1:])); t = None; ids = {}
P = ['codex', 'copilot', 'acp', 'antigravity', 'claude']
try:
    rig.start()
    for p_ in P: os.makedirs(rig.project + '/p' + p_, exist_ok=True)
    c = json.load(open(rig.home + '/.claude.json')); c['projects'][rig.project + '/pclaude'] = {'hasTrustDialogAccepted': True}; json.dump(c, open(rig.home + '/.claude.json', 'w'))
    for p_ in P: ids[p_] = rig.launch(p_, 'start\nSAY ready%s capybara' % p_, cwd=rig.project + '/p' + p_)
    for p_ in P: assert rig.has(ids[p_], 'ready' + p_, 60); rig.settled(ids[p_]); rig.end(ids[p_])
    rig.restart(hard=False); time.sleep(3); o.until_indexed(rig, 30)
    t = T(rig, 150, 40); t.start(); print(trim('\n'.join(l[:34] for l in t.screen().splitlines())))
    for p_ in P:
        t.look('ready' + p_); s = t.go(1.5); print(p_, 'opened', 'ready' + p_ in s, s.splitlines()[0].strip()); t.keys('i', pause=.5); t.type('SAY goeson' + p_, .5); t.keys('Enter', pause=0)
        for w in (.3, 1, 3, 8): time.sleep(w); s = t.screen(); print('   ', w, s.splitlines()[0].strip()[:110], '| typed still there', 'SAY goeson' + p_ in '\n'.join(s.splitlines()[-5:]), '| row', rig.row(ids[p_]).get('mode'), rig.row(ids[p_]).get('provider'), flush=True)
        print('    went on', rig.has(ids[p_], 'goeson' + p_, 5)); t.save('tui4-' + p_)
        if not rig.has(ids[p_], 'goeson' + p_, 1): t.keys('Enter', pause=5); print('    second Enter', rig.has(ids[p_], 'goeson' + p_, 15), t.screen().splitlines()[0].strip())
    print('-- S')
    for p_ in P:
        t.look('ready' + p_); s = t.go(1.5); t.keys('S', pause=.6); s0 = t.screen().splitlines()[0]; time.sleep(6); r = rig.row(ids[p_]); print(p_, 'S ->', s0.strip()[:120], '| row', r.get('mode'), r.get('provider'), 'chat', len(rig.items(ids[p_])), flush=True); t.save('tui4S-' + p_)
        if r.get('mode') != 'stopped': rig.settled(ids[p_]); rig.say(ids[p_], 'SAY after%s' % p_); print('    goes on', rig.has(ids[p_], 'after' + p_, 30), flush=True)
finally:
    if t: t.close()
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
