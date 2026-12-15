// Drives the example extension in headless Chromium against the public mainnet servers: making a
// wallet, syncing, locking and unlocking, a payment it can't afford, relocking when the popup
// closes, and coming back after Chrome stops the background script. It needs the network, so CI
// doesn't run it. Run example-extension/build.sh first, then: npm run test:extension
import assert from "node:assert/strict";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";

const ext = path.resolve(fileURLToPath(import.meta.url), "../../example-extension");
const shown = (id) => `#${id}:not([hidden])`;
const done = (what) => console.log(`ok - ${what}`);

const browser = await chromium.launchPersistentContext("", {
  channel: "chromium",
  headless: true,
  args: [`--disable-extensions-except=${ext}`, `--load-extension=${ext}`],
});
const worker = browser.serviceWorkers()[0] ?? (await browser.waitForEvent("serviceworker"));
const popupUrl = `chrome-extension://${new URL(worker.url()).host}/popup.html`;
const errors = [];

async function openPopup() {
  const page = await browser.newPage();
  page.on("pageerror", (e) => errors.push(e.message));
  await page.goto(popupUrl);
  return page;
}

async function synced(page) {
  await page.waitForFunction(() => /^Up to block/.test(document.getElementById("status").textContent), null, {
    timeout: 120_000,
  });
  return page.textContent("#status");
}

try {
  let page = await openPopup();
  await page.waitForSelector(shown("setup"));
  await page.fill("#new-password", "hunter2");
  await page.click("#set-up");
  await page.waitForSelector(shown("backup"), { timeout: 60_000 });
  assert.equal((await page.textContent("#backup-words")).split(" ").length, 24);
  assert.match(await page.textContent("#backup-birthday"), /^\d+$/);
  await page.click("#backed-up");
  done("a new wallet shows its phrase and birthday once");

  const start = Date.now();
  assert.match(await synced(page), /2 of 2 servers agreed/);
  assert.equal(await page.textContent("#spendable"), "0 XSL");
  assert.match(await page.textContent("#address"), /^xsl1/);
  done(`it syncs with both servers agreeing, in ${((Date.now() - start) / 1000).toFixed(1)} s`);

  assert.ok(await page.isVisible("#send-form"), "a new wallet starts unlocked");
  await page.click("#lock");
  await page.waitForSelector(shown("locked-send"));
  await page.fill("#password", "wrong");
  await page.click("#unlock");
  await page.waitForSelector(shown("error"));
  assert.match(await page.textContent("#error"), /wrong password/);
  await page.fill("#password", "hunter2");
  await page.click("#unlock");
  await page.waitForSelector(shown("send-form"));
  done("it locks, and unlocks only with the right password");

  await page.fill("#to", await page.textContent("#address"));
  await page.fill("#amount", "1");
  await page.click("#prepare");
  await page.waitForFunction(() => /not enough/.test(document.getElementById("error").textContent), null, {
    timeout: 60_000,
  });
  assert.ok(!(await page.isVisible("#confirm")));
  done("a payment it can't afford is refused");

  await page.close();
  page = await openPopup();
  await page.waitForSelector(shown("main"));
  await page.waitForSelector(shown("locked-send"));
  done("closing the popup locks the wallet");

  await page.close();
  const session = await browser.newCDPSession(await browser.newPage());
  await session.send("ServiceWorker.enable");
  await session.send("ServiceWorker.stopAllWorkers");
  page = await openPopup();
  await page.waitForSelector(shown("main"), { timeout: 30_000 });
  await synced(page);
  assert.ok(await page.isVisible("#locked-send"));
  done("after Chrome stops the background script, the wallet comes back locked and syncs");

  page.once("dialog", (d) => d.accept());
  await page.click("#remove");
  await page.waitForSelector(shown("setup"));
  done("removing the wallet starts over");

  assert.deepEqual(errors, []);
  console.log("# all passed");
} finally {
  await browser.close();
}
