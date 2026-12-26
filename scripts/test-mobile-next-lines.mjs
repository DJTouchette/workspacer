#!/usr/bin/env node
// The day and unseen lines of a chat (m-next js/lines.js), held to the cases
// native's conversation/chat_lines.rs is held to.
//   node scripts/test-mobile-next-lines.mjs
process.env.TZ = 'America/New_York';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { chatLines, lineWords, dayOf, reading, reaches } = await import(path.join(root, 'services/hub-rs/assets/web/m-next/js/lines.js'));
const cases = JSON.parse(fs.readFileSync(path.join(root, 'apps/native/tests/fixtures/chat-lines.json'), 'utf8'));
const ms = (t) => (t ? Date.parse(t) : 0);

assert(cases.lines.length >= 20 && cases.reading.length >= 10);
for (const c of cases.lines) {
  const today = dayOf(ms(c.now));
  const rows = c.rows.map(([kind, at, joined]) => ({ kind, at: ms(at), joined: joined === 'joined' }));
  const before = !c.before ? undefined : c.before === 'unread' ? 'unread' : dayOf(ms(c.before));
  const unseen = c.from ? [ms(c.from), c.until ? ms(c.until) : null] : null;
  const drawn = Object.fromEntries([...chatLines(rows, { before, unseen, today })].map(([ix, l]) => [ix, lineWords(l, today).filter(Boolean).join(' · ')]));
  assert.deepEqual(drawn, c.lines, c.name);
}
for (const c of cases.reading) {
  const r = reading();
  c.steps.forEach((s, n) => {
    const newest = s.newest || 0, message = s.message ?? newest;
    let shows = false;
    if (s.do === 'open') r.open(s.hub, newest, message);
    else if (s.do === 'look') r.look(newest, message, !!s.watching, !!s.front);
    else if (s.do === 'back') { shows = r.back(newest, !!s.glance); assert.equal(shows, !!s.shows, `${c.name} step ${n}`); }
    else if (s.do === 'sent') r.sent(newest);
    else if (s.do === 'elsewhere') r.elsewhere(s.at);
    else assert.fail(s.do);
    assert.deepEqual(r.unseen, s.line, `${c.name} step ${n}`);
  });
}
assert(reaches([{ at: 0 }, { at: 5 }], 5) && !reaches([{ at: 0 }, { at: 6 }], 5) && !reaches([], 5));
console.log(`chat lines: ${cases.lines.length} placements and ${cases.reading.length} readings hold`);
