"""The same Claude transcript and Codex rollout read by three versions: what of them is in the chat as the user's, and found?
chatcmp.py   (rows as Claude Code and Codex write them, and as people type them, appended to real files; chats.db made anew by each version)"""
import glob, re, urllib.parse
import rig as rigmod
from rig import *; import search_oracle as o
C = {'name+message': '<command-name>/x</command-name>\n            <command-message>x</command-message>\n            <command-args>zqa01</command-args>', 'message+name': '<command-message>x</command-message>\n<command-name>/x</command-name>\n<command-args>zqa02</command-args>', 'args with markup': '<command-name>/x</command-name>\n<command-message>x</command-message>\n<command-args>fix <b>zqa03</b> & <command-name> tag</command-args>',
 'args with closing args': '<command-name>/x</command-name>\n<command-args>zqa04 </command-args> more</command-args>', 'args several lines': '<command-name>/x</command-name>\n<command-args>zqa05\n\n- two\n</command-args>', '/compact': '<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args></command-args>', '/clear': '<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>',
 'skill': '<command-message>zqs06 is running…</command-message>\n<command-name>/zqs06</command-name>\n<skill-format>true</skill-format>', 'contents': '<command-name>/x</command-name>\n<command-contents>zqc07</command-contents>', 'args first': '<command-args>zqa08</command-args>\n<command-name>/x</command-name>', 'skill-format first': '<skill-format>true</skill-format>\n<command-message>x</command-message>\n<command-name>/zqs09</command-name>',
 'unknown tag behind': '<command-name>/zqa10</command-name>\n<command-message>x</command-message>\n<command-source>user</command-source>', 'stdout': '<local-command-stdout>zqo11 \x1b[1mbold\x1b[22m</local-command-stdout>', 'stdout empty': '<local-command-stdout></local-command-stdout>', 'stdout with its own end': '<local-command-stdout>zqo12 </local-command-stdout> text</local-command-stdout>', 'stderr': '<local-command-stderr>zqo13</local-command-stderr>', 'stdout + stderr': '<local-command-stdout>zqo14</local-command-stdout>\n<local-command-stderr>x</local-command-stderr>', 'stdout unclosed': '<local-command-stdout>zqo15 cut off',
 'caveat': '<local-command-caveat>Caveat: zqo16</local-command-caveat>', 'caveat + command': '<local-command-caveat>Caveat: x</local-command-caveat>\n<command-name>/zqa17</command-name>', 'bash in': '<bash-input>ls zqb18</bash-input>', 'bash out': '<bash-stdout>zqb19</bash-stdout><bash-stderr></bash-stderr>', 'reminder': '<system-reminder>\nzqr20\n</system-reminder>', 'two reminders': '<system-reminder>zqr21</system-reminder>\n<system-reminder>b</system-reminder>', 'reminder quoting its end': '<system-reminder>zqr22 writes </system-reminder> here\n</system-reminder>',
 'reminder with attribute': '<system-reminder origin="x">zqr23</system-reminder>', 'notification': '<task-notification>\n<task-id>1</task-id>\n<summary>zqn24</summary>\n</task-notification>', 'notification + text': '<task-notification>\n<summary>zqn25</summary>\n</task-notification>\nRead the output file to retrieve the result: /tmp/x', 'interrupted': '[Request interrupted by user]', 'typed after': '<command-name>/x</command-name> zqt26 why', 'own xml': '<command-line>zqt27</command-line>', 'plain': 'zqt28'}
skill = '<skill>\n<name>maker</name>\n<path>/s/SKILL.md</path>\n%s\n</skill>'
X = {'codex skill': skill % 'zqk31', 'skill that shows </skill>': skill % 'Write it as <skill>…</skill>. zqk32', 'aborted': '<turn_aborted>\nzqk33 The user interrupted the previous turn on purpose.\n</turn_aborted>', 'aborted unclosed': '<turn_aborted>zqk34', 'subagent': '<subagent_notification>\n{"agent_id":"1","status":{"completed":"zqk35"}}\n</subagent_notification>', 'subagent that shows its end': '<subagent_notification>\n{"status":{"completed":"zqk36 a </subagent_notification> b"}}\n</subagent_notification>', 'skill + typed in one': (skill % 'x') + '\nzqk37 mine',
 'environment': '<environment_context>\n<cwd>zqk38</cwd>\n</environment_context>', 'agents': '# AGENTS.md instructions for /r\n\n<INSTRUCTIONS>\nzqk39\n</INSTRUCTIONS>', 'typed': '<skill> zqk40 is a tag, why?'}
V = {v: rigmod.S + '/bin/%s/dev' % v for v in ('head', 'r3', 'r4')}; rig = Rig('chatcmp')
try:
    rigmod.BIN = V['r4']; rig.start(); c = rig.launch('claude', 'SAY hello'); rig.has(c, 'hello'); rig.settled(c); d = rig.launch('codex', 'SAY hello'); rig.has(d, 'hello'); rig.settled(d); rig.end(c); rig.end(d); time.sleep(1); rig.stop()
    f = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % c)[0]; last = [json.loads(l) for l in open(f) if '"uuid"' in l][-1]['uuid']
    with open(f, 'a') as h:
        for n, t in enumerate(C.values()):
            u = str(uuid.uuid4()); h.write(json.dumps({'type': 'user', 'uuid': u, 'parentUuid': last, 'sessionId': c, 'cwd': rig.project, 'timestamp': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime()), 'message': {'role': 'user', 'content': t if n % 2 else [{'type': 'text', 'text': t}]}}) + '\n'); last = u
    g = [x for x in glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True) if 'SAY hello' in open(x).read()][0]
    old = [l for l in open(g) if '"event_msg"' not in l]; open(g, 'w').writelines(old)   # as Codex before it wrote events
    with open(g, 'a') as h:
        for t in X.values(): h.write(json.dumps({'timestamp': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime()), 'type': 'response_item', 'payload': {'type': 'message', 'role': 'user', 'content': [{'type': 'input_text', 'text': t}]}}) + '\n')
    seen = {}
    for v, b in V.items():
        for x in glob.glob(rig.root + '/data/*chats.db*'): os.remove(x)
        rigmod.BIN = b; rig.start(); rig.items(c); rig.items(d); o.until_indexed(rig, 30)
        for s, T in ((c, C), (d, X)):
            items = rig.items(s)
            for n, t in T.items():
                w = re.search(r'zq\w\d\d', t); w = w[0] if w else {'/compact': '/compact', '/clear': '/clear'}.get(n, n)
                seen.setdefault(n, {})[v] = (','.join(i['kind'].replace('user_message', 'USER') for i in items if w.strip('/') in str(i)) or '-', ','.join(h['kind'] for h in rig.http('GET', '/search?q=' + urllib.parse.quote(w.strip('/')))[1]['results']) or '-')
        rig.stop()
    print('%-28s %-32s %-32s %s' % ('row', *['%s: in chat / found' % v for v in V]))
    for n, r in seen.items(): print('%-28s %s %s' % (n, ' '.join('%-32s' % ' / '.join(r[v]) for v in V), '' if r['r4'] == r['r3'] == r['head'] else '<- differs'))
finally: rig.close()
