// Capture README screenshots from a running BillingHub ACS UI with headless Chrome (no npm packages; Node >= 22).
//   BH_URL=http://127.0.0.1:3000 BH_USER=admin BH_PASS=... node docs/screenshots/capture.mjs
// Uses a throwaway Chrome profile. Run against a demo instance (e.g. ACS + cpe-sim), never production data.
import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const URL0 = process.env.BH_URL || "http://127.0.0.1:3000";
const USER = process.env.BH_USER || "admin";
const PASS = process.env.BH_PASS;
if (!PASS) throw new Error("set BH_PASS");
const OUT = dirname(fileURLToPath(import.meta.url));
const CHROME = process.env.CHROME || [
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "/usr/bin/google-chrome", "/usr/bin/chromium", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
].find(existsSync);
const sleep = ms => new Promise(r => setTimeout(r, ms));

const port = 9400 + Math.floor(Math.random() * 400);
const chrome = spawn(CHROME, ["--headless=new", `--remote-debugging-port=${port}`, `--user-data-dir=${mkdtempSync(join(tmpdir(), "bhshot-"))}`,
  "--no-first-run", "--hide-scrollbars", "--force-color-profile=srgb", "about:blank"], { stdio: "ignore" });

let ws, seq = 0;
const pending = new Map();
const send = (method, params = {}) => new Promise((res, rej) => {
  const id = ++seq; pending.set(id, { res, rej }); ws.send(JSON.stringify({ id, method, params }));
});
const js = async expr => {
  const r = await send("Runtime.evaluate", { expression: expr, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || expr);
  return r.result.value;
};

async function connect() {
  for (let i = 0; i < 50; i++) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
      const page = list.find(t => t.type === "page");
      if (page) return page.webSocketDebuggerUrl;
    } catch {}
    await sleep(200);
  }
  throw new Error("chrome did not start");
}

async function viewport(kind) {
  const m = kind === "mobile" ? { width: 390, height: 844, deviceScaleFactor: 2, mobile: true }
                              : { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false };
  await send("Emulation.setDeviceMetricsOverride", m);
  await send("Emulation.setTouchEmulationEnabled", { enabled: kind === "mobile" });
}
async function open(hash, theme) {
  await send("Page.navigate", { url: `${URL0}/#${hash}` });
  await sleep(1200);
  await js(`localStorage.bhTheme = ${JSON.stringify(theme)}; document.documentElement.dataset.theme = ${JSON.stringify(theme)}; 1`);
  await sleep(1500);
}
async function shot(name) {
  await sleep(500);
  const { data } = await send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(OUT, name), Buffer.from(data, "base64"));
  console.log("saved", name);
}
const drawer = tab => js(`(async () => {
  const row = document.querySelector('#rows tr[data-id]'); openDrawer(row.dataset.id);
  await new Promise(r => setTimeout(r, 1500));
  ${tab ? `document.querySelector('#dTabs [data-t=${tab}]').click(); await new Promise(r => setTimeout(r, 600));` : ""}
  return 1; })()`);

try {
  ws = new WebSocket(await connect());
  await new Promise(r => ws.addEventListener("open", r));
  ws.addEventListener("message", ev => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id); m.error ? p.rej(new Error(m.error.message)) : p.res(m.result); }
  });
  await send("Page.enable"); await send("Runtime.enable");
  await send("Page.navigate", { url: URL0 + "/" }); await sleep(1000);
  const st = await js(`fetch('/api/login', {method:'POST', headers:{'Content-Type':'application/json'},
    body: JSON.stringify({username:${JSON.stringify(USER)}, password:${JSON.stringify(PASS)}})}).then(r => r.status)`);
  if (st !== 200) throw new Error("login failed: " + st);

  await viewport("desktop");
  await open("overview", "dark");  await shot("desktop-dark-ringkasan.png");
  await open("overview", "light"); await shot("desktop-light-ringkasan.png");
  await open("devices", "dark");   await shot("desktop-dark-perangkat.png");
  await drawer("");                await shot("desktop-dark-detail.png");
  await open("devices", "light");  await drawer("wan"); await shot("desktop-light-wan.png");
  await open("conn", "light");     await shot("desktop-light-koneksi.png");

  await viewport("mobile");
  await open("overview", "dark");  await shot("mobile-dark-ringkasan.png");
  await open("overview", "light"); await shot("mobile-light-ringkasan.png");
  await open("devices", "dark");   await shot("mobile-dark-perangkat.png");
  await open("devices", "light");  await drawer(""); await shot("mobile-light-detail.png");
} finally {
  try { ws?.close(); } catch {}
  chrome.kill();
}
