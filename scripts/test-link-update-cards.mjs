#!/usr/bin/env node
// The phone pages' link-update cards (what is new on a linked pull request or
// an attached ticket, and what the user decided about a proposed ticket
// change) against contracts/link-update-message-cases.json: /m-next's
// js/fleet.js and the copy inside mobile.html must read every message the hub
// writes, and every damaged or older one, into the same card.
import fs from 'node:fs';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (p) => fs.readFileSync(path.join(ROOT, p), 'utf8');
const next = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/fleet.js')).href);

// mobile.html is one inline script; take the parser and card out of it.
const html = read('services/hub-rs/assets/web/mobile.html');
const from = html.indexOf('  const LINK_UPDATE_HEADERS'), to = html.indexOf("  /**\n   * Fold the turn list", from);
if (from < 0 || to < 0) { console.error('test-link-update-cards: mobile.html has no link-update section'); process.exit(1); }
const S = { openFleet: new Set() };
const esc = (s) => String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
const mobile = Function('esc', 'C', 'S', 'fleetChip',
  `${html.slice(from, to)}\nreturn { headers: LINK_UPDATE_HEADERS, parseLinkUpdate, linkUpdateCardHtml };`)(esc, { blue: 'blue', red: 'red', green: 'green', amber: 'amber' }, S, (t) => esc(t));

const contract = JSON.parse(read('contracts/link-update-message-cases.json'));
const written = [...contract.messages, ...contract.tickets, ...contract.decisions];
const cases = [...written.map((c) => ({ ...c, text: c.expected })), ...contract.stored];
const titles = {
  'pull-request': /workspacer · pull request update/i,
  ticket: /workspacer · ticket update/i,
  'ticket-proposal': /workspacer · your decision on a ticket/i,
};
const failures = [];
const { headers } = JSON.parse(read('services/hub-rs/assets/link-update-messages.json'));
if (!isDeepStrictEqual(headers, mobile.headers)) failures.push('mobile.html: headers differ from the hub asset');

const pages = {
  'm-next': { parse: next.parseLinkUpdate, card: (m, open) => next.linkUpdateCardHtml(m, { openKey: 'k', open }) },
  'mobile.html': { parse: mobile.parseLinkUpdate, card: (m, open) => { S.openFleet = open; return mobile.linkUpdateCardHtml(m, 'k'); } },
};
for (const [page, { parse, card }] of Object.entries(pages)) {
  for (const c of cases) {
    const got = parse(c.text);
    if (!isDeepStrictEqual(got, c.card)) { failures.push(`${page}: ${c.name}: ${JSON.stringify(got)}`); continue; }
    if (!got) continue;
    const out = card(got, new Set());
    if (!titles[got.source].test(out)) failures.push(`${page}: ${c.name}: the card does not say it is Workspacer's`);
    if (!out.includes(`href="${esc(got.url)}"`)) failures.push(`${page}: ${c.name}: no link to what it is about`);
    const what = got.entries.some((e) => e.event) ? 'update' : 'new comment';
    if (!out.includes(`${got.count} ${what}`)) failures.push(`${page}: ${c.name}: no count`);
    for (const e of got.entries) if (!out.includes(esc(e.place))) failures.push(`${page}: ${c.name}: ${e.place} missing`);
    if (/undefined/.test(out)) failures.push(`${page}: ${c.name}: something undefined was drawn`);
    if (out.includes('was shortened') !== got.truncated) failures.push(`${page}: ${c.name}: shortened note`);
  }
  // Comment text is markup-escaped, and a long one opens on request.
  const long = `<img src=x onerror=alert(1)>\n${'word '.repeat(100)}THE END`;
  for (const event of [null, 'changes-requested']) {
    const msg = { source: 'pull-request', subject: 'o/r #1', url: 'https://x.test/1', count: 1, truncated: false, entries: [{ place: '<b>.rs:1', event, comments: [{ author: event ? '' : '<i>a</i>', body: long }] }] };
    const shut = card(msg, new Set()), opened = card(msg, new Set(['k:link:0.0']));
    if (/<img|<b>|<i>/.test(shut + opened)) failures.push(`${page}: comment markup reached the page`);
    if (shut.includes('THE END') || !opened.includes('THE END')) failures.push(`${page}: a long comment does not collapse and open`);
  }
  // An ordinary message about pull requests is nobody's card.
  if (parse('Please fix the review comments') || parse('')) failures.push(`${page}: an ordinary message parsed`);
}
if (failures.length) { console.error('test-link-update-cards:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log(`test-link-update-cards: ${cases.length} contract messages read the same on both phone pages`);
