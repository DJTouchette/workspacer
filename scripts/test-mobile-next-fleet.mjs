#!/usr/bin/env node
// /m-next's fleet-wake parser (assets/web/m-next/js/fleet.js) against the
// shared grammar fixtures (contracts/fleet-message-cases.json): every wake the
// writer produces must parse back to its kind and entries.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { parseAgentMessage, parseFleetMessage, buildResultView, fleetCardHtml } = await import(
  pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/fleet.js')).href
);
const { cases } = JSON.parse(fs.readFileSync(path.join(ROOT, 'contracts/fleet-message-cases.json'), 'utf8'));
const failures = [];
// Another agent's message names who wrote it.
const agents = JSON.parse(fs.readFileSync(path.join(ROOT, 'contracts/agent-message-cases.json'), 'utf8'));
// The older /m page keeps its own copy of the parser.
const older = /\n  function parseAgentMessage[\s\S]*?\n  }\n/.exec(fs.readFileSync(path.join(ROOT, 'services/hub-rs/assets/web/mobile.html'), 'utf8'))[0];
for (const parse of [parseAgentMessage, new Function(`${older}; return parseAgentMessage;`)()]) {
  for (const c of agents.messages) {
    const got = parse(c.wire);
    if (!got || got.session !== c.session || got.from !== c.sender || got.assistant !== c.assistant || got.text !== c.text) failures.push(`agent message ${JSON.stringify(c.wire)}: ${JSON.stringify(got)}`);
  }
  for (const text of agents.others) if (parse(text)) failures.push(`${JSON.stringify(text)} read as an agent's message`);
}
const fields = ['label', 'sessionId', 'cwd', 'blockedOn', 'stopped', 'ended', 'running', 'failed', 'crossed', 'needsDecision'];
for (const c of cases) {
  const parsed = parseFleetMessage(c.expected);
  const kind = c.kind === 'worker-finished' && c.entries.every((e) => e.failed) ? 'worker-finished' : c.kind;
  if (!parsed) { failures.push(`${c.name}: did not parse`); continue; }
  if (parsed.kind !== kind) failures.push(`${c.name}: kind ${parsed.kind} != ${kind}`);
  if (parsed.entries.length !== c.entries.length) { failures.push(`${c.name}: ${parsed.entries.length} entries != ${c.entries.length}`); continue; }
  c.entries.forEach((want, i) => {
    const got = parsed.entries[i];
    for (const f of fields) {
      if (want[f] === undefined || want[f] === false) continue;
      // A blocked entry prints what it is blocked on in place of its cwd.
      if (f === 'cwd' && got.blockedOn) continue;
      // Where it runs is part of its name.
      const given = f === 'label' && want.hub ? `${want.label} (on ${want.hub})` : want[f];
      const w = f === 'failed' || f === 'crossed' ? String(given).replace(/\s+/g, ' ').trim() : given;
      const g = typeof got[f] === 'string' ? got[f].replace(/\s+/g, ' ').trim() : got[f];
      if (f === 'failed' || f === 'crossed' ? !String(w).startsWith(String(g).replace(/…$/, '')) : g !== w) failures.push(`${c.name}: entry ${i} ${f} ${JSON.stringify(g)} != ${JSON.stringify(w)}`);
    }
  });
}
if (parseFleetMessage('[fleet] Worker finished:\n- not an entry')) failures.push('a malformed bullet parsed');
// A watch for a moment is no crossed threshold; a number is.
const watch = (what) => fleetCardHtml(parseFleetMessage(`[fleet] A threshold you asked to be told about has been crossed:\n- Worker (session:worker-1, cwd /project) — crossed: ${what}`));
if (!/badge success">Finished/.test(watch('finished its turn')) || /threshold/i.test(watch('finished its turn'))) failures.push('a watched finish reads as a threshold');
// How it ended never reads as a green finish.
for (const [what, badge] of [['failed: API Error 529', 'error">Failed'], ['stopped by the user: do not restart it unless asked', 'muted">Stopped by you'],
  ['its process ended: exit code 1', 'error">Process ended'], ['interrupted when the app closed', 'warning">Interrupted']]) {
  const html = watch(what);
  if (!html.includes(`badge ${badge}`) || /--wks-success|Finished/.test(html)) failures.push(`a watched ending: ${what}`);
}
for (const how of ['stopped by the user: do not restart it unless asked', 'its process ended: exit code 1', 'interrupted when the app closed']) {
  const html = fleetCardHtml(parseFleetMessage(`[fleet] Worker ended without finishing its turn:\n- Worker (session:w, cwd /p) — ${how} — last reply: ok`));
  if (/success|Finished/.test(html)) failures.push(`a worker's ending: ${how}`);
}
if (!/3 children still running/.test(fleetCardHtml(parseFleetMessage('[fleet] Worker finished:\n- W (session:w, cwd /p) — has 3 children still running — last reply: waiting')))) failures.push('children still running');
if (!/badge warning">Waiting/.test(watch('waiting for approval; arm another watch to hear when it finishes'))) failures.push('a watched wait');
if (!/threshold crossed/i.test(watch('tokens 1,000 ≥ 900'))) failures.push('a crossed number');
if (!buildResultView('{"merged":true}').fields[0] || buildResultView('{bad').fallback == null) failures.push('result view');
if (failures.length) { console.error('test-mobile-next-fleet:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-fleet: ${cases.length} contract wakes parse`);
