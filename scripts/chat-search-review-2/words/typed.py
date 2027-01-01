"""A person really types or pastes text that begins like one of Workspacer's or a provider's own. Is it in the chat,
and does search find it? typed.py [provider...]   (sessions.sendMessage, the real engine; live, killed and indexed)"""
import sys; sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
from rig import *; import search_oracle as o
provs = sys.argv[1:] or ['claude', 'codex', 'acp']
CASES = {
 'sysreminder+own': '<system-reminder>\nold note\n</system-reminder>\nwhy does my log show NEEDLE',
 'sysreminder open': '<system-reminder is a tag I see in my logs, NEEDLE',
 'command-name+own': '<command-name>/clear</command-name> shows up in my transcript, NEEDLE',
 'task-notif+own': '<task-notification>x</task-notification>\nwhat is this NEEDLE',
 'bash html': '<bash-button color="red"> is my web component, NEEDLE does not render',
 'interrupt log': '[Request interrupted by user]\nthis line is in the log I pasted, NEEDLE please explain',
 'fleet own': '[fleet] is the prefix of our trucks service, NEEDLE fix it',
 'supervisor own': '[supervisor] process manager config NEEDLE is wrong',
 'agents.md own': '# AGENTS.md instructions for the new repo: write them, NEEDLE',
 'continued own': 'This session is being continued from a previous conversation, it says; NEEDLE why',
 'env context own': '<environment_context> is what the parser chokes on NEEDLE',
 'user_instructions': '<user_instructions> tag must be escaped NEEDLE',
 'leading ws': '\n\n   [fleet] leading space NEEDLE',
 'message from': '[Message from the assistant on call] was the subject, NEEDLE',
 'pr updates': '[pull request] Updates on our process NEEDLE',
 'control not start': 'look: [fleet] Worker finished: NEEDLE',
 'control plain': 'plain NEEDLE'}
rig = Rig('typed-' + provs[0]); S = lambda q: rig.bus('sessions.search', dict(query=q))
try:
    rig.start(); known = []
    for p in provs:
        s = rig.launch(p, 'SAY hello'); rig.has(s, 'hello', 60); rig.settled(s)
        for n, (name, text) in enumerate(CASES.items()):
            w = 'zq%s%02dx' % (p[:2], n); rig.say(s, text.replace('NEEDLE', w) + '\nSAY ok%d' % n); rig.has(s, 'ok%d' % n, 40); rig.settled(s); known.append((p, s, name, w))
    for phase in ('live', 'killed', 'indexed'):
        if phase == 'killed': rig.restart()
        if phase == 'indexed': time.sleep(13); print('indexed', o.until_indexed(rig, 30))
        for p, s, name, w in known:
            inchat = [i['kind'] for i in rig.items(s) if i['kind'] in ('user_message', 'slash_command') and w in str(i)]; r = S(w)
            hits = [h['kind'] for h in r['results'] if h['kind'] == 'user']
            if phase == 'live' and not hits: nofind = rig.bus('sessions.find', {'sessionId': s, 'query': w}).get('total'); print('   Find in this chat:', nofind)
            if phase == 'live' or bool(hits) != bool(inchat): print('%-8s %-7s %-18s in chat %-16s found %-9s %s' % (phase, p, name, inchat, hits, r.get('incomplete') or ''))
finally: rig.close()
