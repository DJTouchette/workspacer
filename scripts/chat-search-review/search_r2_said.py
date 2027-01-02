"""Round 2: what CLIs put in as `user` (AGENTS.md, skills, slash commands), live and after an import; one character; words of an agent's task."""
import glob
from rig import *; import search_oracle as o
rig = Rig('r2me-said'); S = lambda q: [(h['kind'], h['snippet'][:70].replace('\n', '⏎'), h['session_id'][:8]) for h in rig.bus('sessions.search', dict(query=q))['results']]
open(rig.project + '/AGENTS.md', 'w').write('# rules\nalways feed the pangolin\n'); open(rig.project + '/CLAUDE.md', 'w').write('always feed the pangolin\n')
os.makedirs(rig.project + '/.claude/commands', exist_ok=True); open(rig.project + '/.claude/commands/fixit.md', 'w').write('Do the okapi dance with $ARGUMENTS\nSAY fixed\n')
try:
    rig.start(); ids = {}
    for p in ('claude', 'codex', 'copilot', 'pi'): ids[p] = rig.launch(p, 'SAY hello %s' % p)
    for p, s in ids.items(): print(p, rig.has(s, 'hello ' + p, 40)); rig.settled(s)
    c = ids['claude']
    rig.say(c, '/fixit walrus'); time.sleep(4); rig.settled(c)
    texts = ['猫', '猫が好き', 'I like 🎉 x', '[fleet] is our trucks repo, fix quoll', '<system-reminder>numbat</system-reminder> is in my log', '[Request interrupted by user]\nwhy this tapir?', 'Implement the re\u2011run ❤️ for wombat', '<command-line>make bandicoot</command-line>', 'see "[ticket] Updates on X" potoroo']
    for x in ('claude', 'codex'):
        for t in texts: rig.say(ids[x], t); time.sleep(1); rig.settled(ids[x])
    Q = ['pangolin', 'okapi', 'walrus', 'fixit', '猫', '🎉', '好', 'quoll', 'numbat', 'tapir', 're-run', '❤', 'bandicoot', 'potoroo', 'a', '#1', 'interrupted', 'system-reminder', 'environment_context']
    def show(phase):
        for q in Q: print(phase, q, len(S(q)), S(q)[:6])
    show('live'); rig.stop()
    for f in glob.glob(rig.root + '/data/*chats.db*'): os.remove(f)
    rig.start(); print('indexed', o.until_indexed(rig, 60)); show('imported')
    for p in ('claude', 'codex'): print(p, [(i['kind'], str(i.get('text') or i.get('name'))[:60]) for i in rig.items(ids[p])][:12])
finally: rig.close()
