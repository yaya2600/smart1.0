// Real-WebView screen page E2E via CDP: right-click agent row -> 桌面管理, then
// inspect WebCodecs decoder config, render counters, canvas, footer text and screenshot.
import fs from "node:fs";

const cdpPort = process.env.SMARTLINK_CDP_PORT || "9333";
const agentId = (process.env.SMARTLINK_AGENT_ID || "").toUpperCase();
const shotPath = process.env.SMARTLINK_WEBVIEW_SHOT || "";

const sleep = ms => new Promise(r => setTimeout(r, ms));
const targets = await fetch(`http://127.0.0.1:${cdpPort}/json`).then(r => r.json());
const page = targets.find(t => t.type === "page");
if (!page) { console.error("no page target"); process.exit(1); }
const ws = new WebSocket(page.webSocketDebuggerUrl);
const pending = new Map();
let nextId = 1;
const consoleErrors = [];
ws.addEventListener("message", ev => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); return; }
  if (msg.method === "Runtime.exceptionThrown") consoleErrors.push(`exception: ${msg.params.exceptionDetails.text}`);
  if (msg.method === "Runtime.consoleAPICalled" && msg.params.type === "error") {
    consoleErrors.push("console.error: " + msg.params.args.map(a => a.value ?? a.description ?? "").join(" "));
  }
});
await new Promise((resolve, reject) => {
  ws.addEventListener("open", resolve);
  ws.addEventListener("error", reject);
});
const send = (method, params = {}) => new Promise((resolve, reject) => {
  const id = nextId++;
  pending.set(id, msg => msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result));
  ws.send(JSON.stringify({ id, method, params }));
});
const evaluate = async expression => {
  const r = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
  return r.result.value;
};
await send("Runtime.enable");
await send("Page.enable");

// Wait until overview table has the freshly checked-in agent row.
let rowInfo = null;
for (let i = 0; i < 60; i++) {
  rowInfo = await evaluate(`(() => {
    const rows = [...document.querySelectorAll("tr.session-row")];
    const match = rows.find(r => (r.textContent || "").toUpperCase().includes(${JSON.stringify(agentId)})) || rows[0];
    return { count: rows.length, found: !!match, text: match ? match.textContent.replace(/\\s+/g, " ").slice(0, 120) : "" };
  })()`);
  if (rowInfo.found) break;
  await sleep(500);
}
if (!rowInfo?.found) {
  console.log(JSON.stringify({ ok: false, stage: "row", rowInfo, consoleErrors }));
  process.exit(2);
}

// Prefer 1080p60 for this verification and install instrumentation before opening screen.
// 同时挂一个每帧变色的极小悬浮块，让 WebView 自身持续产生桌面 present；
// 这样即使没有外部动画窗口，DXGI Desktop Duplication 也能稳定抓到画面变化。
await evaluate(`(() => {
  const anim = document.createElement("div");
  anim.id = "__e2e_anim";
  anim.style.cssText = "position:fixed;right:0;bottom:0;width:24px;height:24px;z-index:2147483647;pointer-events:none;background:#000";
  document.body.appendChild(anim);
  let n = 0;
  const tick = () => {
    n++;
    anim.style.background = "hsl(" + ((n * 37) % 360) + " 90% 50%)";
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
  return true;
})()`);
await evaluate(`(() => {
  try {
    localStorage.setItem("smartlink:screen-target-fps", "60");
    localStorage.setItem("smartlink:screen-max-height", "1080");
  } catch {}
  window.__e2e = {
    decoderConfigs: [], framesSubmitted: 0, framesOutput: 0,
    glDraws: 0, texUploads: 0, draw2d: 0, errors: []
  };
  const wrap = (Ctor, name, fn) => {
    if (!Ctor || !Ctor.prototype || typeof Ctor.prototype[name] !== "function") return;
    const orig = Ctor.prototype[name];
    Ctor.prototype[name] = function (...args) {
      try { fn(args); } catch {}
      return orig.apply(this, args);
    };
  };
  if (window.VideoDecoder) {
    const oc = VideoDecoder.prototype.configure;
    VideoDecoder.prototype.configure = function (cfg) {
      window.__e2e.decoderConfigs.push({
        codec: cfg.codec,
        colorSpace: cfg.colorSpace || null,
        hardwareAcceleration: cfg.hardwareAcceleration,
        optimizeForLatency: cfg.optimizeForLatency,
      });
      return oc.call(this, cfg);
    };
    const od = VideoDecoder.prototype.decode;
    VideoDecoder.prototype.decode = function (chunk) {
      window.__e2e.framesSubmitted++;
      return od.call(this, chunk);
    };
  }
  for (const C of [window.WebGL2RenderingContext, window.WebGLRenderingContext]) {
    wrap(C, "texImage2D", () => window.__e2e.texUploads++);
    wrap(C, "drawArrays", () => window.__e2e.glDraws++);
  }
  wrap(window.CanvasRenderingContext2D, "drawImage", () => window.__e2e.draw2d++);
  window.addEventListener("error", e => window.__e2e.errors.push(String(e.message || e.error)));
  return true;
})()`);

// Right-click the agent row and click "桌面管理".
const opened = await evaluate(`(() => {
  const rows = [...document.querySelectorAll("tr.session-row")];
  const row = rows.find(r => (r.textContent || "").toUpperCase().includes(${JSON.stringify(agentId)})) || rows[0];
  if (!row) return { ok: false, reason: "no row" };
  const rect = row.getBoundingClientRect();
  row.dispatchEvent(new MouseEvent("contextmenu", {
    bubbles: true, cancelable: true, button: 2,
    clientX: rect.left + 60, clientY: rect.top + 20,
  }));
  return { ok: true };
})()`);
if (!opened?.ok) {
  console.log(JSON.stringify({ ok: false, stage: "contextmenu", opened, consoleErrors }));
  process.exit(2);
}
let menuText = "";
for (let i = 0; i < 20; i++) {
  const menu = await evaluate(`(() => {
    const items = [...document.querySelectorAll(".row-menu [role=menuitem]")];
    return items.map(b => b.textContent.trim());
  })()`);
  menuText = menu.join(",");
  if (menu.some(t => t.includes("桌面管理"))) break;
  await sleep(150);
}
const clicked = await evaluate(`(() => {
  const b = [...document.querySelectorAll(".row-menu [role=menuitem]")].find(x => x.textContent.includes("桌面管理"));
  if (!b) return { ok: false, menu: ${JSON.stringify(menuText)} };
  b.click();
  return { ok: true };
})()`);
if (!clicked?.ok) {
  console.log(JSON.stringify({ ok: false, stage: "menu", clicked, consoleErrors }));
  process.exit(2);
}

const readState = async () => evaluate(`(() => {
  const canvas = document.querySelector(".screen-canvas");
  const status = document.querySelector(".workbench-status");
  const panel = document.querySelector(".screen-panel");
  const err = document.querySelector(".term-error-pop");
  const hint = document.querySelector(".screen-hint");
  const e = window.__e2e || {};
  return {
    hasPanel: !!panel,
    hasCanvas: !!canvas,
    headerHeight: panel ? Math.round((panel.querySelector(".panel-head")?.getBoundingClientRect().height) || 0) : 0,
    actionsHeight: panel ? Math.round((panel.querySelector(".panel-actions")?.getBoundingClientRect().height) || 0) : 0,
    statusOverflow: status ? status.scrollWidth > status.clientWidth + 1 : true,
    metricsOverflow: (() => {
      const m = status?.querySelector(".workbench-status-metrics");
      return m ? m.scrollWidth > m.clientWidth + 1 : false;
    })(),
    hasSeparateSubtabs: !!document.querySelector(".workbench-subtabs"),
    hasOverviewHeaderInDock: !!document.querySelector("#sessionsPanel > .panel-head"),
    tabShortcut: document.querySelector(".workbench-tab-main")?.getAttribute("aria-keyshortcuts") || "",
    tabTitle: document.querySelector(".workbench-tab-main")?.getAttribute("title") || "",
    badgeTitle: document.querySelector(".workbench-status .workbench-badge")?.getAttribute("title") || "",
    metricTitles: [...document.querySelectorAll(".workbench-status-metrics .workbench-metric")].map(
      el => el.getAttribute("title") || ""
    ),
    canvas: canvas ? { w: canvas.width, h: canvas.height, clientW: canvas.clientWidth, clientH: canvas.clientHeight } : null,
    statusText: status ? status.innerText.replace(/\\s+/g, " ").trim() : "",
    errorText: err ? err.innerText.replace(/\\s+/g, " ").trim() : "",
    hintText: hint ? hint.innerText.replace(/\\s+/g, " ").trim() : "",
    framesSubmitted: e.framesSubmitted || 0,
    glDraws: e.glDraws || 0,
    texUploads: e.texUploads || 0,
    draw2d: e.draw2d || 0,
    decoderConfigs: e.decoderConfigs || [],
    errors: e.errors || [],
  };
})()`);

// Wait for panel + first frames.
let first = null;
const deadline = Date.now() + 25000;
while (Date.now() < deadline) {
  const s = await readState();
  if (!first && s.hasPanel) first = s;
  if (s.hasCanvas && (s.glDraws > 0 || s.draw2d > 0) && s.framesSubmitted > 5) break;
  await sleep(300);
}
const samples = [];
for (let i = 0; i < 8; i++) {
  await sleep(1000);
  samples.push(await readState());
}
const final = samples[samples.length - 1] || await readState();
const firstFrameMatch = /首帧\s+(\d+)\s*ms/.exec(final.statusText || "");
const firstFrameMs = firstFrameMatch ? Number(firstFrameMatch[1]) : null;

// 截图前移除悬浮动画块，避免截图角落出现测试标记。
await evaluate(`(() => { const el = document.getElementById("__e2e_anim"); if (el) el.remove(); return true; })()`);
await sleep(150);

let shotSaved = false;
if (shotPath) {
  try {
    const shot = await send("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(shotPath, Buffer.from(shot.data, "base64"));
    shotSaved = true;
  } catch (e) {
    consoleErrors.push(`screenshot: ${e}`);
  }
}

const firstOk =
  final.hasPanel &&
  final.hasCanvas &&
  final.canvas.w > 0 &&
  final.framesSubmitted > 10 &&
  final.glDraws + final.draw2d > 10 &&
  final.statusText.includes("fps") &&
  final.statusText.includes("H.264") &&
  firstFrameMs !== null &&
  final.decoderConfigs.some(c => c.colorSpace && c.colorSpace.primaries === "bt709" && c.colorSpace.matrix === "bt709" && c.colorSpace.fullRange === false) &&
  final.errors.length === 0 &&
  final.headerHeight > 0 &&
  final.headerHeight <= 52 &&
  final.actionsHeight <= 40 &&
  !final.statusOverflow &&
  !final.metricsOverflow &&
  !final.hasSeparateSubtabs &&
  !final.hasOverviewHeaderInDock &&
  final.tabShortcut === "Alt+1" &&
  final.tabTitle.includes("Alt+1") &&
  final.badgeTitle.includes("Ctrl+Tab") &&
  final.metricTitles.some(t => t.includes("首帧")) &&
  final.metricTitles.some(t => t.includes("FEC/NACK"));

// ---- 窄窗口工具栏：隐藏返回文字与协议角标，右侧二级视图与全屏仍在视口内 ----
let narrowInfo = { skipped: true };
let narrowOk = true;
try {
  await send("Emulation.setDeviceMetricsOverride", {
    width: 600, height: 800, deviceScaleFactor: 1, mobile: false,
  });
  await sleep(250);
  narrowInfo = await evaluate(`(() => {
    const tabs = document.querySelector(".workbench-tabs");
    const back = document.querySelector(".workbench-back-label");
    const badge = document.querySelector(".workbench-tab .workbench-badge");
    const list = document.querySelector(".workbench-tabs-list");
    const tail = document.querySelector(".workbench-tabs-tail");
    const tailRect = tail ? tail.getBoundingClientRect() : null;
    return {
      viewport: window.innerWidth,
      backHidden: back ? getComputedStyle(back).display === "none" : false,
      badgeHidden: badge ? getComputedStyle(badge).display === "none" : false,
      listScrollable: list ? list.scrollWidth >= list.clientWidth : false,
      tailInViewport: tailRect ? tailRect.right <= window.innerWidth + 1 && tailRect.left >= 0 : false,
      toolbarOverflow: tabs ? tabs.scrollWidth > tabs.clientWidth + 1 : true,
    };
  })()`);
  await send("Emulation.clearDeviceMetricsOverride");
  await sleep(150);
  narrowOk = narrowInfo.backHidden && narrowInfo.badgeHidden && narrowInfo.tailInViewport && !narrowInfo.toolbarOverflow;
} catch (e) {
  narrowInfo = { skipped: false, error: String(e) };
  narrowOk = false;
}

// ---- 关闭标签再重新打开：验证停流保温与二次首帧延迟 ----
const framesBeforeClose = final.framesSubmitted;
const closed = await evaluate(`(() => {
  const btn = document.querySelector(".workbench-tab.is-selected .workbench-tab-close")
    || document.querySelector(".workbench-tab-close");
  if (!btn) return false;
  btn.click();
  return true;
})()`);
await sleep(1200); // 等待 Screen 卸载的 500ms 延迟 stop 送达 agent 并进入保温态
let reopenInfo = { closed, reopened: false, firstFrameMs: null, statusText: "", framesSubmitted: 0, errors: [] };
if (closed) {
  let rowReady = false;
  for (let i = 0; i < 40; i++) {
    rowReady = await evaluate(`(() => {
      const rows = [...document.querySelectorAll("tr.session-row")];
      return rows.some(r => (r.textContent || "").toUpperCase().includes(${JSON.stringify(agentId)})) || rows.length > 0;
    })()`);
    if (rowReady) break;
    await sleep(200);
  }
  if (rowReady) {
    await evaluate(`(() => {
      const rows = [...document.querySelectorAll("tr.session-row")];
      const row = rows.find(r => (r.textContent || "").toUpperCase().includes(${JSON.stringify(agentId)})) || rows[0];
      const rect = row.getBoundingClientRect();
      row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: rect.left + 60, clientY: rect.top + 20 }));
      return true;
    })()`);
    let menu2 = [];
    for (let i = 0; i < 20; i++) {
      menu2 = await evaluate(`[...document.querySelectorAll(".row-menu [role=menuitem]")].map(b => b.textContent.trim())`);
      if (menu2.some(t => t.includes("桌面管理"))) break;
      await sleep(150);
    }
    const clicked2 = await evaluate(`(() => {
      const b = [...document.querySelectorAll(".row-menu [role=menuitem]")].find(x => x.textContent.includes("桌面管理"));
      if (!b) return false;
      b.click();
      return true;
    })()`);
    if (clicked2) {
      const deadline2 = Date.now() + 20000;
      while (Date.now() < deadline2) {
        const s = await readState();
        reopenInfo = s;
        if (s.hasCanvas && s.framesSubmitted > framesBeforeClose + 5 && /首帧\s+\d+\s*ms/.test(s.statusText || "")) break;
        await sleep(200);
      }
      await sleep(800);
      reopenInfo = await readState();
      const m = /首帧\s+(\d+)\s*ms/.exec(reopenInfo.statusText || "");
      reopenInfo.firstFrameMs = m ? Number(m[1]) : null;
      reopenInfo.reopened = true;
    }
  }
}
const reopenOk =
  reopenInfo.reopened &&
  reopenInfo.hasCanvas &&
  reopenInfo.framesSubmitted > framesBeforeClose + 5 &&
  reopenInfo.firstFrameMs !== null &&
  (reopenInfo.errors || []).length === 0;

const ok = firstOk && reopenOk && reopenInfo.firstFrameMs <= 700 && narrowOk;

console.log(JSON.stringify({
  ok,
  rowInfo,
  menuText,
  panels: { screenPanel: final.hasPanel, canvas: final.canvas, shotSaved },
  firstSeen: first ? { statusText: first.statusText, hints: first.hintText } : null,
  final: {
    firstFrameMs,
    headerHeight: final.headerHeight,
    actionsHeight: final.actionsHeight,
    statusOverflow: final.statusOverflow,
    metricsOverflow: final.metricsOverflow,
    hasSeparateSubtabs: final.hasSeparateSubtabs,
    hasOverviewHeaderInDock: final.hasOverviewHeaderInDock,
    tabShortcut: final.tabShortcut,
    tabTitle: final.tabTitle,
    badgeTitle: final.badgeTitle,
    metricTitles: final.metricTitles,
    narrow: narrowInfo,
    statusText: final.statusText,
    errorText: final.errorText,
    hintText: final.hintText,
    framesSubmitted: final.framesSubmitted,
    glDraws: final.glDraws,
    texUploads: final.texUploads,
    draw2d: final.draw2d,
    decoderConfigs: final.decoderConfigs,
    errors: final.errors,
  },
  reopen: {
    closed,
    reopened: reopenInfo.reopened,
    firstFrameMs: reopenInfo.firstFrameMs,
    statusText: reopenInfo.statusText,
    framesSubmitted: reopenInfo.framesSubmitted,
    errors: reopenInfo.errors || [],
  },
  samples: samples.map(s => ({
    statusText: s.statusText,
    framesSubmitted: s.framesSubmitted,
    glDraws: s.glDraws,
    draw2d: s.draw2d,
  })),
  consoleErrors,
}, null, 2));
process.exit(ok ? 0 : 3);
