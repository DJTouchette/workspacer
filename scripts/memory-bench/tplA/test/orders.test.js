import test from 'node:test';
import assert from 'node:assert';
import { readFileSync } from 'node:fs';
import { clampQuantity } from '../src/util.js';
test('fixtures', () => {
  let fx;
  try { fx = JSON.parse(readFileSync('build/fixtures.json', 'utf8')); }
  catch { throw new Error('fixtures not built'); }
  assert.equal(fx.schema, 1, `fixture schema ${fx.schema}, expected 1`);
  assert.equal(clampQuantity(fx.items[0]), 0);
});
