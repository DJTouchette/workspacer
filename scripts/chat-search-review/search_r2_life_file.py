"""claude|codex: the provider's file unreadable (the engine runs without root's right to read anything), moved away, and back."""
from search_r2_life_lib import *
p = sys.argv[1]; rig = Rig('r2life-file-' + p)
old = rig.command
rig.command = lambda *a: (['setpriv', '--bounding-set', '-dac_override,-dac_read_search', '--inh-caps', '-dac_override,-dac_read_search'] if a[0] == 'serve' else []) + old(*a)
def until(q, id, secs=9):
    t = time.time(); incs = []
    while time.time() - t < secs:
        h, inc = hits(rig, q, id); incs.append(inc)
        if h: return 'found after %.1f s' % (time.time() - t), incs[0]
        time.sleep(.5)
    return 'NOT FOUND in %d s' % secs, incs[-1]
try:
    rig.start(); ids = {}
    for k in ('perm', 'move', 'dir'):
        i = ids[k] = rig.launch(p, 'ask%s\nSAY said%sone ok' % (k, k)); rig.has(i, 'said%sone' % k, 40); rig.settled(i); rig.end(i, 10)
    time.sleep(6); [hits(rig, 'zzz') for _ in range(2)]
    for k, hide, back in (('perm', lambda f: os.chmod(f, 0), lambda f: os.chmod(f, 0o600)), ('move', lambda f: os.rename(f, f + '.away'), lambda f: os.rename(f + '.away', f)), ('dir', lambda f: (os.rename(f, f + '.away'), os.mkdir(f)), lambda f: (os.rmdir(f), os.rename(f + '.away', f)))):
        i = ids[k]; f = file_of(rig, p, 'said%sone' % k); time.sleep(5.2); outside(rig, p, f, 'more\nSAY said%stwo ok' % k); print('  ', k, 'in file', 'said%stwo' % k in open(f).read()); hide(f)
        print('  ', k, 'hidden: new words', until('said%stwo' % k, i, 7), '| old words', until('said%sone' % k, i, 3)[0], '| import says', [x['why'][:90] for x in rig.http('GET', '/chats/import')[1]['failed']], flush=True)
        back(f); print('  ', k, 'back: new words', until('said%stwo' % k, i, 20), flush=True)
        if 'NOT' in until('said%stwo' % k, i, 1)[0]:
            outside(rig, p, f, 'more\nSAY said%sthree ok' % k); print('  ', k, 'after it grew', until('said%sthree' % k, i, 12), until('said%stwo' % k, i, 3)[0], flush=True)
    rig.restart(); print('   restarted', [(k, until('said%stwo' % k, ids[k], 15)) for k in ids])
finally: over(rig)
