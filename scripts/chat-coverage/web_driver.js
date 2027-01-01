// A Chromium the web*.py tests drive over stdin: one JSON line {id, js} in, one
// {id, value | error} out. `js` is the body of an async function that sees
// `browser`, `kept` (an object that lives as long as this process) and `sleep`.
const { chromium } = require('playwright');
const readline = require('readline');
const kept = {};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const AsyncFunction = (async () => {}).constructor;
(async () => {
  const browser = await chromium.launch();
  const say = (v) => process.stdout.write(JSON.stringify(v) + '\n');
  for await (const line of readline.createInterface({ input: process.stdin })) {
    const { id, js } = JSON.parse(line);
    try { say({ id, value: (await new AsyncFunction('browser', 'kept', 'sleep', js)(browser, kept, sleep)) ?? null }); }
    catch (e) { say({ id, error: String((e && e.message) || e) }); }
  }
  await browser.close();
})();
