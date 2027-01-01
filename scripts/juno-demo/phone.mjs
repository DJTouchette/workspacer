#!/usr/bin/env node
// The phone page (/m-next) of the app demo.sh started, in a phone-sized browser
// that stays paired between runs.
//
//   phone.mjs shot NAME [HASH] [STEP...]    NAME-dark.png and NAME-light.png
//   phone.mjs run [HASH] [STEP...]          the same steps once, without pictures
//   demo.sh pair                            pairs it (the link comes on stdin)
//
// HASH is a page (#/, #/s/<session>). A STEP is tap=SELECTOR, type=TEXT, wait=MS
// or see=TEXT (wait until it shows). Steps of `shot` run once per theme, so give
// the ones that change something to `run`.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const { chromium } = createRequire(import.meta.url)('playwright');
const home = process.env.JUNO_DEMO_HOME || path.join(os.homedir(), 'juno-demo');

const [command, ...rest] = process.argv.slice(2);
const name = command === 'shot' ? rest.shift() : '';
if (!['shot', 'run', 'pair'].includes(command) || (command === 'shot' && !name)) {
  console.error('phone.mjs shot NAME [HASH] [STEP...] | run [HASH] [STEP...]');
  process.exit(2);
}
const hash = rest[0]?.startsWith('#') ? rest.shift() : '#/';
const port = JSON.parse(fs.readFileSync(path.join(home, 'data/config/running-ports.json'), 'utf8')).hub;
const base = `http://127.0.0.1:${port}/m-next/`;

const context = await chromium.launchPersistentContext(path.join(home, 'phone'), {
  args: ['--no-sandbox'], viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true, serviceWorkers: 'block',
});
const page = context.pages()[0] || await context.newPage();
page.setDefaultTimeout(15000);
page.on('pageerror', (e) => console.error('page error:', e.message));

async function open(theme) {
  await page.goto(base);
  if (theme) await page.evaluate((chosen) => localStorage.setItem('wks.mnext.theme', JSON.stringify({ match: false, theme: chosen })), theme);
  await page.goto('about:blank');
  await page.goto(base + hash);
  await page.waitForTimeout(2500);
  for (const step of rest) {
    const [, verb, value] = /^(\w+)=(.*)$/s.exec(step) || [];
    if (verb === 'tap') await page.locator(value).last().tap();
    else if (verb === 'type') await page.keyboard.type(value);
    else if (verb === 'see') await page.getByText(value).last().waitFor();
    else if (verb === 'wait') await page.waitForTimeout(Number(value));
    else throw new Error(`not a step: ${step}`);
    await page.waitForTimeout(600);
  }
}

try {
  if (command === 'pair') {
    await page.goto(fs.readFileSync(0, 'utf8').trim());
    await page.waitForTimeout(2500);
    const { paired } = await page.evaluate(() => fetch('/auth/pair').then((r) => r.json()));
    if (!paired) throw new Error('the phone was not paired');
    console.log('paired');
  } else if (command === 'run') await open('');
  else for (const theme of ['dark', 'light']) {
    await open(theme);
    const file = path.join(home, 'shots', `${name}-${theme}.png`);
    await page.screenshot({ path: file });
    console.log(file);
  }
} finally { await context.close(); }
