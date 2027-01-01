"""A message of a person's own XML, or that ends in one of ours, when the chat is read from Claude's transcript again (chats.db gone, as
for a chat from before the saved chats): is it still in the chat, and found?   reread.py [pty]   (COV_BIN for another version)"""
import glob
from rig import *; import search_oracle as o
rig = Rig('reread'); CASES = ['<command-line>make zqaax</command-line>', '<command-line>make zqbbx</command-line>\n<command-output>error 2</command-output>', '<skill>checks zqccx</skill>', '<command>zqddx</command>', 'why zqeex\n<system-reminder>n</system-reminder>', '<system-reminder>n</system-reminder>\nwhy zqffx', '<command-name>/x</command-name> zqggx', 'plain zqhhx']
try:
    rig.start(); s = rig.launch('claude', 'SAY hello', **({'transport': 'pty'} if 'pty' in __import__('sys').argv else {})); rig.has(s, 'hello'); rig.settled(s)
    for c in CASES: n = len(rig.items(s)); rig.say(s, c); end = time.time() + 20; [time.sleep(.2) for _ in iter(lambda: time.time() < end and not any(i['kind'] == 'assistant_text' for i in rig.items(s)[n:]), False)]; rig.settled(s)
    def see(what):
        for c in CASES:
            w = c[c.index('zq'):][:5]; chat = [i['kind'] for i in rig.items(s) if i['kind'] != 'assistant_text' and w in str(i)]; r = rig.http('GET', '/search?q=' + w)[1]
            print('%-9s %-5s in chat %-18s found %-10s %s' % (what, w, chat, [h['kind'] for h in r['results'] if h['kind'] == 'user'], c[:50].replace('\n', ' / ')), flush=True)
    see('live'); rig.end(s); rig.stop()
    for f in glob.glob(rig.root + '/data/*chats.db*'): os.remove(f)
    rig.start(); rig.items(s); o.until_indexed(rig, 30); see('reread')
finally: rig.close()
