// Screenshots of the VPN L2TP menu for docs/l2tp-summon.md (headless Chrome, no npm packages; Node >= 22).
//   BH_URL=http://127.0.0.1:3000 BH_USER=admin BH_PASS=... node docs/screenshots/capture-l2tp.mjs
// Run against a demo instance with example routers (e.g. "mt-pusat" connected), never production data.
// Output: docs/assets/l2tp-*.webp
import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const URL0 = process.env.BH_URL || "http://127.0.0.1:3000";
const USER = process.env.BH_USER || "admin";
const PASS = process.env.BH_PASS;
const PING = process.env.BH_PING || "10.195.0.25";
if (!PASS) throw new Error("set BH_PASS");
const OUT = join(dirname(fileURLToPath(import.meta.url)), "..", "assets");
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
async function shot(name, full = false) {
  await sleep(600);
  const p = { format: "webp", quality: 88 };
  if (full) {
    const h = await js(`Math.ceil(document.querySelector('#main').scrollHeight + 0)`);
    await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: Math.max(820, h), deviceScaleFactor: 1.5, mobile: false });
    await sleep(500);
  }
  const { data } = await send("Page.captureScreenshot", p);
  writeFileSync(join(OUT, name), Buffer.from(data, "base64"));
  if (full) await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 820, deviceScaleFactor: 1.5, mobile: false });
  console.log("saved", name);
}

try {
  ws = new WebSocket(await connect());
  await new Promise(r => ws.addEventListener("open", r));
  ws.addEventListener("message", ev => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) { const p = pending.get(m.id); pending.delete(m.id); m.error ? p.rej(new Error(m.error.message)) : p.res(m.result); }
  });
  await send("Page.enable"); await send("Runtime.enable");
  await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 820, deviceScaleFactor: 1.5, mobile: false });
  await send("Page.navigate", { url: URL0 + "/" }); await sleep(1000);
  await js(`localStorage.bhTheme = "light"; 1`);
  const st = await js(`fetch('/api/login', {method:'POST', headers:{'Content-Type':'application/json'},
    body: JSON.stringify({username:${JSON.stringify(USER)}, password:${JSON.stringify(PASS)}})}).then(r => r.status)`);
  if (st !== 200) throw new Error("login failed: " + st);
  await js(`location.hash = "#vpn"; 1`); await send("Page.reload", {}); await sleep(3000);

  // 1. halaman lengkap, dengan hasil tes ping
  await js(`(async () => { const f = document.querySelector('#vpnPing'); f.host.value = ${JSON.stringify(PING)};
    f.requestSubmit(); for (let i = 0; i < 40 && document.querySelector('#vpnPingOut').hidden; i++) await new Promise(r => setTimeout(r, 250));
    await new Promise(r => setTimeout(r, 4500)); return 1; })()`);
  await shot("l2tp-1-halaman.webp", true);

  // 2. dialog tambah router (diisi contoh, tidak disimpan)
  await js(`document.querySelector('#main').scrollTop = 0; document.querySelector('#vpnAdd').click(); 1`); await sleep(500);
  await js(`(() => { const f = document.querySelector('#fdlgF'); f.name.value = 'mt-cabang-utara';
    f.subnets.value = '10.30.0.0/23\\n10.31.0.0/24'; f.note.value = 'Cabang Utara'; return 1; })()`);
  await shot("l2tp-2-tambah.webp");
  await js(`document.querySelector('#fdlgF [data-x]').click(); 1`); await sleep(400);

  // 3. dialog script MikroTik
  await js(`document.querySelector('[data-vscript="mt-pusat"]').click(); 1`); await sleep(600);
  await shot("l2tp-3-script.webp");
  await js(`document.querySelector('#fdlgF [data-x]').click(); 1`);
} finally {
  try { ws?.close(); } catch {}
  chrome.kill();
}
