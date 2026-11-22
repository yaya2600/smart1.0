// 场景 35 的 CDP 辅助脚本：在已拉起 WebView2 调试端口的 SmartLink 窗口里，
// 直接调用前端同一套 Tauri 命令，避免场景去猜 HTTP 接口（v2 内部零 HTTP）。
// 输入全部走环境变量，stdout 只输出一行 JSON，供 Python 侧解析。
const cdpPort = process.env.SMARTLINK_CDP_PORT || '9333';
const mode = process.env.SMARTLINK_CDP_MODE || 'both';
const agentId = process.env.SMARTLINK_AGENT_ID || '';
const remotePath = process.env.SMARTLINK_REMOTE_PATH || '';
const screenPayload = process.env.SMARTLINK_SCREEN_PAYLOAD || '';

if (!['start', 'download', 'both'].includes(mode)) {
  console.error(`CDP_ERROR: unknown mode ${mode}`);
  process.exit(1);
}
if (!agentId || !remotePath) {
  console.error('CDP_ERROR: SMARTLINK_AGENT_ID / SMARTLINK_REMOTE_PATH required');
  process.exit(1);
}
if (typeof WebSocket !== 'function') {
  console.error('CDP_ERROR: global WebSocket missing (need Node 22+)');
  process.exit(1);
}

// 取调试端口上的页面目标；Tauri 只有一个页面，type==="page" 即主窗口。
const targets = await fetch(`http://127.0.0.1:${cdpPort}/json`).then(r => r.json());
const page = targets.find(t => t.type === 'page');
if (!page) {
  console.error('CDP_ERROR: no page target');
  process.exit(1);
}

const ws = new WebSocket(page.webSocketDebuggerUrl);
const pending = new Map();
let nextId = 1;
ws.addEventListener('message', ev => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) {
    pending.get(msg.id)(msg);
    pending.delete(msg.id);
  }
});
await new Promise((resolve, reject) => {
  ws.addEventListener('open', resolve);
  ws.addEventListener('error', reject);
});

const send = (method, params = {}) => new Promise((resolve, reject) => {
  const id = nextId++;
  pending.set(id, msg => (msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result)));
  ws.send(JSON.stringify({ id, method, params }));
});

// returnByValue + awaitPromise：invoke 返回 Promise，必须等它落地再取值，
// 否则拿到的是空对象，失败信息也会被吞掉。
const evaluate = async expression => {
  const r = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) {
    const detail = r.exceptionDetails.exception?.description || r.exceptionDetails.text;
    throw new Error(`evaluate failed: ${detail}`);
  }
  return r.result.value;
};

await send('Runtime.enable');

const hasInvoke = await evaluate('typeof window.__TAURI_INTERNALS__?.invoke === "function"');
if (hasInvoke !== true) {
  console.error('CDP_ERROR: no __TAURI_INTERNALS__.invoke');
  process.exit(1);
}

// 屏幕流启动体与 master/src/lib/screenStreamCommand.ts 的 buildScreenStreamTask 保持一致：
// DemonID 必须大写十六进制，CommandID 是 DemonCommand::ScreenStream 的十进制值。
const startScreen = () => evaluate(`window.__TAURI_INTERNALS__.invoke("agent_task", ${JSON.stringify({
  body: {
    TaskID: '',
    CommandID: '2590',
    CommandLine: 'screen-stream start',
    DemonID: agentId.toUpperCase(),
    PayloadBase64: screenPayload,
  },
})})`);

// agent_download 的 Rust 侧签名是 (agent_id: String, remote_path: String)；
// agent_id 只按十六进制解析，所以调用方必须传 8 位大写 hex。
const startDownload = () => evaluate(`window.__TAURI_INTERNALS__.invoke("agent_download", ${JSON.stringify({
  agentId,
  remotePath,
})})`);

const result = {};
try {
  if (mode === 'start' || mode === 'both') {
    result.start = await startScreen();
  }
  if (mode === 'download' || mode === 'both') {
    result.download = await startDownload();
  }
  console.log(JSON.stringify({ mode, result: result ?? null }));
  process.exit(0);
} catch (err) {
  console.error(`CDP_ERROR: ${err && err.message ? err.message : String(err)}`);
  process.exit(1);
}