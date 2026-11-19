// 本机 UI 冒烟：通过 CDP 真正点击侧栏导航与会话抽屉，逐页抓渲染指标与控制台错误。
// 运行前提：先跑同目录的 launch.py，它负责拉起带 --remote-debugging-port=<端口> 的 SmartLink.exe。
// 端口默认 9333，可用环境变量 UI_SMOKE_CDP_PORT 覆盖，必须与 launch.py 保持一致。
const cdpPort = process.env.UI_SMOKE_CDP_PORT || "9333";
const targets = await fetch(`http://127.0.0.1:${cdpPort}/json`).then(r => r.json());
const page = targets.find(t => t.type === "page");
if (!page) { console.log("NO_PAGE"); process.exit(1); }

const ws = new WebSocket(page.webSocketDebuggerUrl);
let nextId = 1;
const pending = new Map();
const consoleErrors = [];
ws.addEventListener("message", ev => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); return; }
  if (msg.method === "Log.entryAdded" && ["error", "warning"].includes(msg.params.entry.level)) {
    consoleErrors.push(`${msg.params.entry.level}: ${msg.params.entry.text}`);
  }
  if (msg.method === "Runtime.exceptionThrown") {
    consoleErrors.push(`exception: ${msg.params.exceptionDetails.text}`);
  }
});
await new Promise((resolve, reject) => { ws.addEventListener("open", resolve); ws.addEventListener("error", reject); });

const send = (method, params = {}) => new Promise((resolve, reject) => {
  const id = nextId++;
  pending.set(id, msg => msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result));
  ws.send(JSON.stringify({ id, method, params }));
});
await send("Runtime.enable");
await send("Log.enable");

const sleep = ms => new Promise(r => setTimeout(r, ms));
const evaluate = async expression => {
  const r = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) return { __exception: r.exceptionDetails.text };
  return r.result.value;
};

// 每页的通用渲染指标：文字量、shadcn 插槽数、表格数、残留原生 select、无 className 的裸 button
const snapshot = async label => {
  const data = await evaluate(`(() => ({
    title: document.title,
    hash: location.hash,
    bodyChars: document.body.innerText.length,
    firstText: document.body.innerText.replace(/\\s+/g, " ").slice(0, 140),
    slots: document.querySelectorAll("[data-slot]").length,
    tables: document.querySelectorAll("[data-slot=table]").length,
    nativeSelect: document.querySelectorAll("select:not([data-slot])").length,
    bareButtons: [...document.querySelectorAll("button")].filter(b => !b.className).length,
    dialogs: document.querySelectorAll("[role=dialog]").length,
    errorOverlay: document.querySelectorAll("vite-error-overlay, #webpack-dev-server-client-overlay").length
  }))()`);
  console.log(label, JSON.stringify(data));
  return data;
};

let pass = 0, fail = 0;
const results = [];

// 侧栏 11 项：优先点真实 <a href="#/...">，匹配不到再退回改 location.hash。
const NAV = [
  ["会话总览", "/"],
  ["监听管理", "/listeners"],
  ["载荷生成", "/payloads"],
  ["AI 对话", "/ai-chat"],
  ["知识库", "/knowledge"],
  ["脚本仓库", "/scripts"],
  ["运行日志", "/logs"],
  ["事件流", "/events"],
  ["抓取结果", "/loot"],
  ["作业中心", "/jobs"],
  ["系统信息", "/system"],
];

const navByClick = async (label, path) => {
  const outcome = await evaluate(`(() => {
    const link = document.querySelector('a[href="#${path}"]');
    if (link) { link.click(); return "LINK"; }
    const btn = [...document.querySelectorAll("button,a")]
      .filter(e => e.textContent.replace(/\\s+/g, " ").includes(${JSON.stringify(label)}))
      .sort((a, b) => a.textContent.length - b.textContent.length)[0];
    if (btn) { btn.click(); return "TEXT"; }
    location.hash = "#${path}";
    return "HASH";
  })()`);
  await sleep(600);
  const data = await snapshot(`NAV:${label}:${outcome}`);
  const ok = data.hash === "#" + path && data.bodyChars > 100 && data.errorOverlay === 0;
  ok ? pass++ : fail++;
  results.push(`${ok ? "PASS" : "FAIL"} ${label} → ${data.hash} (${outcome}, chars=${data.bodyChars})`);
};

await snapshot("BOOT");
for (const [label, path] of NAV) await navByClick(label, path);

// 会话抽屉：默认「仅在线」开关是开着的，而本机 55 条会话全部离线，
// 所以先把开关关掉让历史会话列出来，再点第一行打开抽屉。
const openFirstRow = async () => {
  await evaluate(`location.hash = "#/"; "ok"`);
  await sleep(800);
  const switched = await evaluate(`(() => {
    const sw = document.querySelector('[role=switch][aria-checked=true]');
    if (!sw) return "ALREADY_OFF";
    sw.click();
    return "CLICKED";
  })()`);
  await sleep(600);
  const rows = await evaluate(`document.querySelectorAll("tbody tr").length`);
  const clicked = await evaluate(`(() => { const row = document.querySelector("tbody tr"); if (!row) return "NO_ROW"; row.click(); return "OK"; })()`);
  await sleep(500);
  return { switched, rows, clicked };
};

const opened = await openFirstRow();
const drawerShot = await snapshot(`DRAWER:open:${opened.clicked}`);
const drawerOk = opened.clicked === "OK" && drawerShot.dialogs >= 1;
drawerOk ? pass++ : fail++;
results.push(`${drawerOk ? "PASS" : "FAIL"} 会话抽屉打开 rows=${opened.rows} 开关=${opened.switched} dialogs=${drawerShot.dialogs}`);

// 抽屉里的三个入口：控制台可点；文件/屏幕对休眠会话必须禁用并给出原因提示。
const actions = await evaluate(`(() => {
  const btns = [...document.querySelectorAll("[role=dialog] button")];
  const pick = text => btns.filter(b => b.textContent.replace(/\\s+/g, " ").includes(text))[0];
  const read = text => { const b = pick(text); return b ? { disabled: b.disabled === true, title: b.title || "" } : null; };
  return { terminal: read("打开控制台"), files: read("文件传输"), screen: read("屏幕监控") };
})()`);
console.log("DRAWER_ACTIONS", JSON.stringify(actions));
const actionsOk = actions.terminal !== null && actions.files !== null && actions.screen !== null
  && actions.files.disabled === true && actions.screen.disabled === true;
actionsOk ? pass++ : fail++;
results.push(`${actionsOk ? "PASS" : "FAIL"} 抽屉入口 终端=可点 文件禁用=${actions.files?.disabled} 屏幕禁用=${actions.screen?.disabled}`);

// 点「打开控制台」应带 agent 跳转到交互终端
const terminalClick = await evaluate(`(() => {
  const b = [...document.querySelectorAll("[role=dialog] button")].filter(x => x.textContent.includes("打开控制台"))[0];
  if (!b) return "NOT_FOUND";
  b.click();
  return "OK";
})()`);
await sleep(900);
const terminalShot = await snapshot(`DRAWER:terminal:${terminalClick}`);
const terminalOk = terminalClick === "OK" && terminalShot.hash === "#/terminal" && terminalShot.dialogs === 0;
terminalOk ? pass++ : fail++;
results.push(`${terminalOk ? "PASS" : "FAIL"} 抽屉→终端 → ${terminalShot.hash} chars=${terminalShot.bodyChars}`);

// 文件 / 屏幕页面本身能正常渲染（无会话时是空态，不等于白屏）。
// 判定必须看各页面自己的面板根节点：只查文字量会被「上一页内容还在」的假象骗过（PLAN §11.27）。
for (const [label, path, sel] of [["文件传输页", "/files", ".files-panel"], ["屏幕监控页", "/screen", ".screen-panel"]]) {
  await evaluate(`location.hash = "#${path}"; "ok"`);
  await sleep(900);
  const data = await snapshot(`PAGE:${label}`);
  const panel = await evaluate(`!!document.querySelector(${JSON.stringify(sel)})`);
  const ok = data.hash === "#" + path && panel === true && data.errorOverlay === 0;
  ok ? pass++ : fail++;
  results.push(`${ok ? "PASS" : "FAIL"} ${label} → ${data.hash} panel=${panel} chars=${data.bodyChars}`);
}

// 回归：在文件页停留 2.5 s 后再切屏幕 / 监听。
// 旧缺陷（PLAN §11.27）会在文件页空态下自激渲染，把 React 调度器饿死：
// 地址栏变了、DOM 却永远停在文件传输，只有刷新才能恢复。
// 所以这里必须逐页确认目标面板真的出现，并在 2 s 内观察到 DOM 变更。
const expectRoute = async (label, path, sel) => {
  await evaluate(`location.hash = "#${path}"; "ok"`);
  const domChanged = await evaluate(`new Promise(resolve => {
    const started = performance.now();
    const target = ${JSON.stringify(sel)};
    if (document.querySelector(target)) return resolve({ ms: 0, hit: true });
    const observer = new MutationObserver(() => {
      if (document.querySelector(target)) {
        observer.disconnect();
        resolve({ ms: Math.round(performance.now() - started), hit: true });
      }
    });
    observer.observe(document.body, { childList: true, subtree: true });
    setTimeout(() => { observer.disconnect(); resolve({ ms: Math.round(performance.now() - started), hit: false }); }, 2000);
  })`);
  await sleep(400);
  const data = await snapshot(`ROUTE:${label}`);
  const panel = await evaluate(`!!document.querySelector(${JSON.stringify(sel)})`);
  const ok = data.hash === "#" + path && panel === true && data.errorOverlay === 0 && domChanged?.hit === true;
  ok ? pass++ : fail++;
  results.push(`${ok ? "PASS" : "FAIL"} ${label} → ${data.hash} panel=${panel} 命中=${domChanged?.hit} 用时=${domChanged?.ms}ms`);
};

await expectRoute("文件→屏幕", "/screen", ".screen-panel");
await sleep(2500);
await expectRoute("屏幕→监听", "/listeners", ".listener-panel");
await expectRoute("监听→文件", "/files", ".files-panel");
await sleep(2500);
await expectRoute("文件→屏幕(二次)", "/screen", ".screen-panel");

console.log("RESULTS");
for (const line of results) console.log("  " + line);
console.log(`SUMMARY pass=${pass} fail=${fail} consoleIssues=${consoleErrors.length}`);
console.log("CONSOLE_ISSUES", JSON.stringify(consoleErrors.slice(0, 20)));
ws.close();
process.exit(fail === 0 ? 0 : 2);
