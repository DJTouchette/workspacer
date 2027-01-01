// The m-next side of parity.py: the same lines, by search.js.
import fs from 'node:fs'; import rl from 'node:readline';
const src = fs.readFileSync(process.argv[2], 'utf8').replace(/^import .*$/gm, '') .replace(/^export /gm, '');
const m = new Function('can', 'askEverywhere', 'missing', 'TOO_SHORT', src + '\nreturn {fold, wordsIn, saysAll, placesOf, isEnough, marked};')(() => true, null, null, 'short');
for await (const line of rl.createInterface({ input: process.stdin })) {
  const { q, t } = JSON.parse(line), words = m.wordsIn(q);
  const joined = m.marked(t, q).map((x) => x[0]).join('');
  console.log(JSON.stringify({ enough: m.isEnough(q), words, all: m.saysAll(t, words), places: m.placesOf(t, words), fold: m.fold(t).low, whole: joined === t }));
}
