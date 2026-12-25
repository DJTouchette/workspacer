// Writes landing/shots/social.png from social.html. Run it after app-dark.webp changes.
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
const { chromium } = createRequire(import.meta.url)('playwright');
const at = (p) => fileURLToPath(new URL(p, import.meta.url));
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1200, height: 630 } });
await page.goto('file://' + at('social.html'), { waitUntil: 'networkidle' });
await page.screenshot({ path: at('../../landing/shots/social.png') });
await browser.close();
