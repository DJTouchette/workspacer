// Hub-like shared memory: one JSON file, one writer at a time, append + supersede.
import { readFileSync, writeFileSync, existsSync, mkdirSync, rmdirSync, renameSync } from 'node:fs';
import readline from 'node:readline';
const F = process.env.MEM_FILE, PROJECT = process.env.MEM_PROJECT;
const load = () => existsSync(F) ? JSON.parse(readFileSync(F, 'utf8')) : [];
const redact = t => t.replace(/\b(?:sk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35})/g, '[redacted]');
const lock = f => { for (let i = 0; i < 500; i++) { try { mkdirSync(F + '.lock'); } catch { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10); continue; } try { return f(); } finally { rmdirSync(F + '.lock'); } } throw new Error('busy'); };
const live = ns => { const dead = new Set(ns.filter(n => !n.forgotten).map(n => n.supersedes)); return ns.filter(n => !n.forgotten && !dead.has(n.id)); };
const mine = ns => live(ns).filter(n => n.scope === 'user' || n.project === PROJECT);
const line = n => `- [${n.scope}] ${n.key}: ${n.text} (id ${n.id}, ${n.at.slice(0, 10)})`;
const save = ns => { writeFileSync(F + '.tmp', JSON.stringify(ns, null, 1)); renameSync(F + '.tmp', F); };
const tools = [
 { name: 'memory_note', description: 'Save one fact to the memory shared by every agent this user runs, whichever provider. scope "user" = true of the user in every project; "project" = this project only. key = short slug naming the topic. To correct or update a saved note, pass its id as supersedes.', inputSchema: { type: 'object', properties: { scope: { enum: ['user', 'project'] }, key: { type: 'string' }, text: { type: 'string', description: 'One or two sentences, with the reason if known.' }, supersedes: { type: 'string' } }, required: ['scope', 'key', 'text'] } },
 { name: 'memory_recall', description: 'Search the shared memory by words. Returns matching notes for this project and the user.', inputSchema: { type: 'object', properties: { query: { type: 'string' } }, required: ['query'] } },
 { name: 'memory_forget', description: 'Remove a saved note that is wrong or no longer true.', inputSchema: { type: 'object', properties: { id: { type: 'string' } }, required: ['id'] } }];
const call = (name, a) => lock(() => {
  const ns = load();
  if (name === 'memory_note') { const n = { id: 'n' + (ns.length + 1), scope: a.scope, key: a.key, text: redact(a.text).slice(0, 600), project: a.scope === 'project' ? PROJECT : undefined, supersedes: a.supersedes, at: new Date().toISOString() }; const same = mine(ns).filter(m => m.key === a.key && m.scope === a.scope && m.id !== a.supersedes); ns.push(n); save(ns); return `Saved ${n.id}.` + (same.length ? ` Another live note has this key: ${same.map(line).join('; ')}. If yours replaces it, forget it.` : ''); }
  if (name === 'memory_forget') { const n = ns.find(m => m.id === a.id); if (!n) return 'No such note.'; n.forgotten = true; save(ns); return 'Forgotten.'; }
  const w = a.query.toLowerCase().split(/\W+/).filter(x => x.length > 1);
  const hits = mine(ns).map(n => [w.filter(x => (n.key + ' ' + n.text).toLowerCase().includes(x)).length, n]).filter(h => h[0]).sort((x, y) => y[0] - x[0]).slice(0, 12);
  return hits.length ? hits.map(h => line(h[1])).join('\n') : 'No matching notes.';
});
if (process.argv[2] === 'digest') { // newest first, 4,000 characters
  const ns = mine(load()).reverse(); let out = '', n = 0; for (const x of ns) { const l = line(x) + '\n'; if (out.length + l.length > 4000) break; out += l; n++; }
  process.stdout.write(ns.length ? out + (n < ns.length ? `(${ns.length - n} older notes not shown: search them with memory_recall)\n` : '') + (process.env.MEM_INDEX && n < ns.length ? 'Their topics: ' + ns.slice(n).map(x => x.key).join(', ') + '\n' : '') : '(none yet)\n');
} else readline.createInterface({ input: process.stdin }).on('line', l => {
  const m = JSON.parse(l); if (m.id === undefined) return;
  let r; if (m.method === 'initialize') r = { protocolVersion: m.params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'workspacer', version: '1' } };
  else if (m.method === 'tools/list') r = { tools }; else if (m.method === 'tools/call') { try { r = { content: [{ type: 'text', text: call(m.params.name, m.params.arguments) }] }; } catch (e) { r = { isError: true, content: [{ type: 'text', text: String(e) }] }; } } else r = {};
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, result: r }) + '\n'); });
