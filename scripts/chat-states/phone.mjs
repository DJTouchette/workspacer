#!/usr/bin/env node
// Pictures of the phone page in every state (states.mjs), from a running hub.mjs.
//   node scripts/chat-states/phone.mjs <out dir> [state id…]
import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';
import { STATES } from './states.mjs';

const { chromium } = createRequire(import.meta.url)('playwright');
const [out, ...ids] = process.argv.slice(2);
const base = `http://127.0.0.1:${process.env.PORT || 7799}`;
fs.mkdirSync(out, { recursive: true });
const browser = await chromium.launch({ args: ['--no-sandbox'] });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let bad = 0;
async function capture(s) {
  const o = s.phone || {};
  const context = await browser.newContext({ viewport: { width: o.width || 390, height: o.height || 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
  await context.addCookies([{ name: 'state', value: s.id, url: base }]);
  await context.addInitScript(([theme, text, simple]) => {
    localStorage.setItem('wks.mnext.theme', JSON.stringify({ match: false, theme }));
    localStorage.setItem('wks.mnext.simpleChat', simple ? '1' : '0');
    if (text) localStorage.setItem('wks.mnext.textSize', String(text));
  }, [s.theme || 'dark', s.text, s.simple !== false]);
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => { bad++; console.error(s.id, 'page error:', e.message); });
  try {
    await page.goto(`${base}/m-next/#/s/${s.id}`);
    await page.waitForSelector(s.items.length ? '.thread > :not(.empty)' : '.empty b', { timeout: 8000 });
    await sleep(s.stream ? 2200 : 700);
    for (const sel of o.tap || []) { await page.locator(sel).first().evaluate((el) => el.click()); await sleep(350); }
    if (o.send) { await page.fill('[data-input]', o.send); await page.locator('button[data-send]').tap(); await sleep(700); }
    if (o.top) { await page.evaluate(() => { const el = document.querySelector('[data-scroll]'); el.dispatchEvent(new Event('touchstart')); el.scrollTop = 0; }); await sleep(900); await page.evaluate(() => { document.querySelector('[data-scroll]').scrollTop = 0; }); await sleep(500); }
    await page.screenshot({ path: path.join(out, `${s.id}.png`) });
  } catch (e) { bad++; console.error(s.id, e.message.split('\n')[0]); }
  await context.close();
}
const todo = STATES.filter((x) => x.phone !== false && (!ids.length || ids.includes(x.id)));
await Promise.all(Array.from({ length: 4 }, async () => { while (todo.length) await capture(todo.shift()); }));
await browser.close();
process.exit(bad ? 1 : 0);
