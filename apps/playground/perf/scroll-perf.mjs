// Scroll perf check: drives Chrome (headless, over CDP) through bursts of wheel
// events on the `?scroll` playground page and reports long tasks, frame gaps,
// blank frames (no `.cm-line` under the viewport) and the CPU profile's top
// self-time functions. Needs the playground dev server running.
//
//   vp dev --port 1440 (in apps/playground), then
//   node apps/playground/perf/scroll-perf.mjs [url] [--profile]
//
// Numbers are Chrome/Blink on this machine, not WKWebView: compare runs of the
// same script before and after a change, never against the app.
import { spawn } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const url =
  process.argv.find((a) => a.startsWith("http")) ?? "http://localhost:1440/?scroll&lines=4000";
const PROFILE = process.argv.includes("--profile");
const arg = (name, dflt) =>
  process.argv.find((a) => a.startsWith(`--${name}=`))?.split("=")[1] ?? dflt;
const DELTA = Number(arg("delta", 120)); // px per wheel event
const EVERY = Number(arg("every", 16)); // ms between wheel events
const EDIT = process.argv.includes("--edit"); // an edit at the top right before scrolling: the syntax tree below it is stale
const VARIANT = arg("variant", "base"); // base | nowrap (CSS experiment: unwrapped lines, stable height estimates)
const chromePath =
  process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const port = 9400 + Math.floor(Math.random() * 400);
const chrome = spawn(
  chromePath,
  [
    `--headless=new`,
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${mkdtempSync(join(tmpdir(), "pg-perf-"))}`,
    "--window-size=1200,900",
    "--disable-renderer-backgrounding",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "about:blank",
  ],
  { stdio: "ignore" },
);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
await sleep(2500);
const tabs = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
const ws = new WebSocket(tabs.find((t) => t.type === "page").webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let id = 0;
const pending = new Map();
ws.onmessage = (e) => {
  const m = JSON.parse(e.data);
  if (m.id && pending.has(m.id)) {
    pending.get(m.id)(m);
    pending.delete(m.id);
  }
};
const send = (method, params = {}) =>
  new Promise((r) => {
    const i = ++id;
    pending.set(i, r);
    ws.send(JSON.stringify({ id: i, method, params }));
  });
const ev = async (expression) => {
  const r = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (r.result.exceptionDetails) throw new Error(JSON.stringify(r.result.exceptionDetails));
  return r.result.result.value;
};
await send("Runtime.enable");
await send("Page.enable");
await send("Emulation.setFocusEmulationEnabled", { enabled: true });
await send("Page.bringToFront");
await send("Page.navigate", { url });
await sleep(9000);

if (VARIANT !== "base") {
  const css = {
    nowrap: ".cm-lineWrapping{white-space:pre!important}",
  }[VARIANT];
  await ev(
    `document.head.appendChild(Object.assign(document.createElement("style"),{textContent:${JSON.stringify(css)}}))`,
  );
}
// In-page probes: long tasks, frame gaps, blank frames while scrolling.
await ev(`(() => {
  const P = (window.__perf = { long: [], gaps: [], blank: 0, frames: 0, uncovered: [] });
  new PerformanceObserver((l) => { for (const e of l.getEntries()) P.long.push(Math.round(e.duration)); }).observe({ entryTypes: ["longtask"] });
  let last = performance.now();
  const sc = window.__scroller;
  const tick = (t) => {
    P.frames++;
    P.gaps.push(Math.round(t - last)); last = t;
    // blank = nothing of the note under two probe points near the scroller's top and bottom
    const r = sc.getBoundingClientRect();
    const hit = (y) => document.elementFromPoint(r.left + r.width / 2, y)?.closest(".cm-line, .cm-content") ;
    const up = hit(r.top + 60), dn = hit(r.bottom - 60);
    if (!up?.classList.contains("cm-line") && !dn?.classList.contains("cm-line")) P.blank++;
    else if (!up?.classList.contains("cm-line") || !dn?.classList.contains("cm-line")) P.uncovered.push(1);
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
})()`);
if (PROFILE) {
  await send("Profiler.enable");
  await send("Profiler.setSamplingInterval", { interval: 200 });
  await send("Profiler.start");
}
if (EDIT) await ev(`window.__view.dispatch({changes:{from:0,insert:"x"}}); 0`);
const x = 600,
  y = 450;
setTimeout(() => {
  console.error("timeout");
  chrome.kill();
  process.exit(1);
}, 100000);
await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
// 3 bursts of fast scrolling (`--delta` px per event, one event per `--every` ms), a pause between. Events are
// fired without awaiting each answer, so a busy page cannot stall the driver.
for (let burst = 0; burst < 3; burst++) {
  for (let i = 0; i < 250; i++) {
    void send("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: 0, deltaY: DELTA });
    await sleep(EVERY);
  }
  await sleep(600);
}
await sleep(1500);
let profile = null;
if (PROFILE) profile = (await send("Profiler.stop")).result.profile;
const out =
  await ev(`(() => { const P = window.__perf; P.treeLen = 0; const g = [...P.gaps].sort((a,b)=>a-b);
  return { scrollTop: Math.round(window.__scroller.scrollTop), frames: P.frames, p50gap: g[Math.floor(g.length*.5)], p95gap: g[Math.floor(g.length*.95)], maxgap: g.at(-1), gapsOver50: g.filter(x=>x>50).length,
    longTasks: P.long.length, longMax: Math.max(0, ...P.long), longSum: P.long.reduce((a,b)=>a+b,0), blankFrames: P.blank, uncoveredFrames: P.uncovered.length, uncoveredMaxPx: Math.max(0, ...P.uncovered) } })()`);
console.log(JSON.stringify({ ...out }, null, 1));
if (profile) {
  const byId = new Map(profile.nodes.map((n) => [n.id, n]));
  const self = new Map();
  const dt = profile.timeDeltas;
  profile.samples.forEach((s, i) => {
    self.set(s, (self.get(s) ?? 0) + (dt[i] ?? 0));
  });
  const agg = new Map(),
    aggUrl = new Map();
  for (const [nid, us] of self) {
    const f = byId.get(nid).callFrame;
    const name = `${f.functionName || "(anon)"} ${f.url.split("/").slice(-1)[0].split("?")[0]}:${f.lineNumber}`;
    agg.set(name, (agg.get(name) ?? 0) + us);
    const u =
      f.url
        .replace(/^.*\/(node_modules\/\.vite\/deps\/|src\/|features\/|@fs\/)/, "$1")
        .split("?")[0] || "(native)";
    aggUrl.set(u, (aggUrl.get(u) ?? 0) + us);
  }
  const top = (m, n) =>
    [...m]
      .sort((a, b) => b[1] - a[1])
      .slice(0, n)
      .map(([k, v]) => `${(v / 1000).toFixed(0).padStart(6)}ms ${k}`)
      .join("\n");
  console.log("\nTOP SELF TIME BY FUNCTION\n" + top(agg, 25));
  console.log("\nTOP SELF TIME BY FILE\n" + top(aggUrl, 15));
}
chrome.kill();
process.exit(0);
