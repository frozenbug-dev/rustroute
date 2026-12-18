// Screenshot a viewer URL once the map is idle. `playwright` is resolved from PLAYWRIGHT_DIR
// (a directory with node_modules) or the CWD; PW_CHROMIUM overrides the browser executable.
// Usage: node viewer/shoot.mjs <out.png> <url> [width height]
import { createRequire } from 'node:module';

const require = createRequire(`${process.env.PLAYWRIGHT_DIR ?? process.cwd()}/`);
const { chromium } = require('playwright');

const [out, url, width = '1280', height = '800'] = process.argv.slice(2);
const browser = await chromium.launch({
  executablePath: process.env.PW_CHROMIUM || undefined,
  args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'],
});
const page = await browser.newPage({ viewport: { width: +width, height: +height } });
page.on('pageerror', e => console.error('page error:', e.message));
page.on('console', m => { if (m.type() === 'error') console.error('console:', m.text()); });
await page.goto(url);
await page.waitForFunction(() => window.viewerMap?.loaded() && window.viewerMap.areTilesLoaded() && window.viewerReady !== false,
  null, { timeout: 60000, polling: 250 });
await page.waitForTimeout(1500);
await page.screenshot({ path: out });
console.log(out);
await browser.close();
