"""A person really types or pastes text that begins like one of Workspacer's or a provider's own. Is it in the chat,
and does search find it? typed.py [provider...]   (sessions.sendMessage, the real engine; live, killed and indexed)"""
import sys; sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
from rig import *; import search_oracle as o
provs = sys.argv[1:] or ['claude', 'codex', 'acp']
REPORT = '[fleet] Reports from agents you started:\n- A (session:a, cwd /x) — last reply: done\nWrite to the user only when the work they asked for is done or needs them; otherwise answer only: Noted.'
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
 'control plain': 'plain NEEDLE',
 'own xml command-line': '<command-line>make NEEDLE</command-line>',
 'own xml two tags': '<command-line>make NEEDLE</command-line>\n<command-output>error 2</command-output>',
 'own xml skill': '<skill>Write a skill that checks NEEDLE</skill>',
 'words before reminder': 'why NEEDLE?\n<system-reminder>\nold note\n</system-reminder>',
 'report + words': REPORT + '\n\nwhat does NEEDLE mean here?', 'words + report': 'what does NEEDLE mean here?\n\n' + REPORT, 'report + same line': REPORT + ' NEEDLE?',
 'report crlf + words': (REPORT + '\n\nNEEDLE?').replace('\n', '\r\n'), 'mark + words': '[Request interrupted by user]\nNEEDLE', 'bom': '\ufeff<system-reminder>n</system-reminder>\nNEEDLE', 'fenced': '```\n<system-reminder>n</system-reminder>\n```\nNEEDLE'}
rig = Rig('typed-' + provs[0]); S = lambda q: rig.bus('sessions.search', dict(query=q))
def until_more(s, n):
    end = time.time() + 20
    while time.time() < end and not any(i['kind'] == 'assistant_text' for i in rig.items(s)[n:]): time.sleep(.3)
try:
    rig.start(); known = []
    for p in provs:
        s = rig.launch(p, 'SAY hello'); rig.has(s, 'hello', 60); rig.settled(s)
        for n, (name, text) in enumerate(CASES.items()):
            w = 'zq%s%02dx' % (p[:2], n); bare = name.startswith('own xml'); n0 = len(rig.items(s)); rig.say(s, text.replace('NEEDLE', w) + ('' if bare else '\nSAY ok%d' % n)); rig.has(s, 'ok%d' % n, 40) if not bare else until_more(s, n0); rig.settled(s); known.append((p, s, name, w))
        # while it works, and with a picture
        open(rig.project + '/p.png', 'wb').write(__import__('base64').b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='))
        rig.say(s, 'SLOW 4\nSAY slowly'); time.sleep(1)
        for name, more in (('steered', {'delivery': 'steer'}), ('with a picture', {'images': [{'path': rig.project + '/p.png'}]})):
            w = 'zq%s%sx' % (p[:2], name[:2])
            try: rig.bus('sessions.sendMessage', dict(sessionId=s, text=REPORT + '\n' + w + ' mine\nSAY ok' + name[:3], **more)); rig.has(s, 'ok' + name[:3], 30); rig.settled(s); known.append((p, s, name, w))
            except Exception as e: print(p, name, 'refused', str(e)[:120])
    for phase in ('live', 'killed', 'indexed'):
        if phase == 'killed': rig.restart()
        if phase == 'indexed': time.sleep(13); print('indexed', o.until_indexed(rig, 30))
        for p, s, name, w in known:
            inchat = [i['kind'] for i in rig.items(s) if i['kind'] in ('user_message', 'slash_command') and w in str(i)]; r = S(w)
            hits = [h['kind'] for h in r['results'] if h['kind'] == 'user']
            if phase == 'live' and not hits: nofind = rig.bus('sessions.find', {'sessionId': s, 'query': w}).get('total'); print('   Find in this chat:', nofind)
            if phase == 'live' or bool(hits) != bool(inchat): print('%-8s %-7s %-18s in chat %-16s found %-9s %s' % (phase, p, name, inchat, hits, r.get('incomplete') or ''))
finally: rig.close()
