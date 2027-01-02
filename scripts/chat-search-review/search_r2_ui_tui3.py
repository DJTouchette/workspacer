"""wks-tui: messages of one agent that follow each other (one part), long ones, markup between; the same words in each. Also code fences and tables left open."""
from search_r2_ui_lib import *
rig, ids, tx = base('r2ui-tui3', n=30); t = None; L = ids['long']
def long(k, w): return '\n\n'.join(['## Step %s%d' % (w, k)] + ['%s%d line %d says this and that' % (w, k, j) for j in range(12)] + ['mend the %s now' % w] + ['%s%d tail %d' % (w, k, j) for j in range(6)])
more = [('user', 'go')] + [('assistant', long(k, 'weasel')) for k in range(8)] + [('user', 'again')]
odd = ['```\nopen fence %d\ncode mend the ferret now' , '| a | b |\n|---|---|\n| fer%d | mend the ferret now |', '- item %d\n  - mend the ferret now', '> quote %d\n> mend the ferret now', 'plain %d\nmend the ferret now', '1. first %d\n2. mend the ferret now\n', '```\nopen fence %d\nmend the ferret now\n```']
more += [('assistant', (x % k) + '\n\nafter%d ' % k + 'filler words ' * 200) for k, x in enumerate(odd)] + [('user', 'thanks')] + [('assistant', 'end %d' % k) if k % 2 else ('user', 'ask %d' % k) for k in range(20)]
try:
    rows(rig, L, rig.project + '/long', more); time.sleep(1)
    for q in ('weasel0', 'weasel4'): rig.http('GET', '/search?q=' + q)
    o.until_indexed(rig, 30); t = T(rig, 150, 40); t.start()
    for rep in range(2):
        for k in range(8):
            t.look('"mend the weasel" weasel%d' % k); s = t.go(1.5); b = body(s); print(rep, 'weasel', k, 'OK' if any('weasel%d' % k in l for l in b[:6]) and any('mend the weasel' in l for l in b) else 'WRONG', b[1:4], flush=True)
        for k in range(len(odd)):
            t.look('"mend the ferret" after%d' % k); s = t.go(1.5); b = body(s); print(rep, 'odd', k, 'OK' if 'mend the ferret' in s and re.search(r'(fence|fer|item|quote|plain|first) ?%d\b' % k, s) else 'WRONG', b[1:5], flush=True)
        t.save('tui3'); print(trim(t.screen())[:60])
finally:
    if t: t.close()
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
