#!/usr/bin/env node
// The website's pictures of the phone page (/m-next), from a running hub.mjs.
//   PORT=7820 node scripts/landing-shots/phone.mjs <out dir> [name...]
import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';

const { chromium } = createRequire(import.meta.url)('playwright');
// name, session it is about, page, what is tapped before the picture
const SHOTS = [
  ['phone-list', 's-upload', '#/'],
  ['phone-approval', 's-upload', '#/s/s-upload'],
  ['phone-question', 's-billing', '#/s/s-billing'],
  ['phone-changes', 's-upload', '#/s/s-upload', ['.files[data-changes]', '[data-i="0"]']],
];
const [out, ...names] = process.argv.slice(2);
// The page shows the first part of the name it was opened by: the computer of Settings, Remote.
const base = `http://studio.localhost:${process.env.PORT || 7820}`;
fs.mkdirSync(out, { recursive: true });
const browser = await chromium.launch({ args: ['--no-sandbox'] });
let failed = false;
async function capture([shot, session, hash, taps = []], theme) {
  const name = `${shot}-${theme}`;
  if (names.length && !names.includes(name)) return;
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
  await context.addCookies([{ name: 'state', value: session, url: base }]);
  await context.addInitScript((chosen) => {
    localStorage.setItem('wks.mnext.theme', JSON.stringify({ match: false, theme: chosen }));
    localStorage.setItem('wks.mnext.simpleChat', '1');
  }, theme);
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => { failed = true; console.error(name, 'page error:', e.message); });
  try {
    await page.goto(`${base}/m-next/${hash}`);
    await page.waitForTimeout(2500);
    for (const selector of taps) { await page.locator(selector).last().evaluate((el) => el.click()); await page.waitForTimeout(1000); }
    await page.screenshot({ path: path.join(out, `${name}.png`) });
    console.log('captured', name);
  } catch (e) { failed = true; console.error(name, e.message); }
  await context.close();
}
await Promise.all(SHOTS.flatMap((shot) => ['dark', 'light'].map((theme) => capture(shot, theme))));
await browser.close();
process.exit(failed ? 1 : 0);
