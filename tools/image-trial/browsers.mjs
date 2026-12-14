// Renders one page in the named engine and saves a screenshot of it.
import { chromium, firefox, webkit } from 'playwright-core';

const [engine, path] = process.argv.slice(2);
const browser = await { chromium, firefox, webkit }[engine].launch({ chromiumSandbox: true });
try {
  const page = await browser.newPage({ viewport: { width: 96, height: 64 }, deviceScaleFactor: 1 });
  await page.setContent('<style>html{background:#e7a729}body{margin:0;width:48px;height:100vh;background:#135389}</style><body></body>');
  await page.screenshot({ path });
} finally {
  await browser.close();
}
