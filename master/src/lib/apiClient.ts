//! teamserver REST 客户端（前端侧）。
//!
//! 为什么统一走 Tauri command 而不是浏览器 fetch：
//! teamserver 没有任何 CORS 响应头，浏览器 fetch 会在预检阶段被拦截；
//! teamserver 使用自签 TLS 证书，浏览器也无法通过证书校验。
//! 由 Rust 侧 `api_get` 命令发出请求可同时绕开这两个限制，
//! 详见 master/src-tauri/src/api.rs 的模块注释。
// Tauri command 桥接函数。
//
// 刻意不做顶层静态解构：`@tauri-apps/api/core` 在没有 Tauri runtime 的环境
// （例如浏览器里直接打开 vite dev 页面预览）下导出的对象不含 invoke，
// 顶层解构会得到 undefined，之后任意调用都以
// "Cannot read properties of undefined (reading 'invoke')" 崩掉。
// 改为在真正调用时惰性解析，就能把「环境缺失」这个真实原因暴露成明确错误。
type TauriInvoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

let cachedInvoke: TauriInvoke | undefined;

/** 惰性取得 Tauri invoke；运行环境缺失时抛出可读错误而非 TypeError。 */
/**
 * 判定当前是否运行在 Tauri 窗口内。
 *
 * 注意不能只判断 `mod.inoke` 是不是函数：`@tauri-apps/api` 的 invoke 实现
 * 就是 `window.__TAURI_INTERNALS__.invoke(cmd, args, options)`，函数本身在普通
 * 浏览器里同样存在且可调用，只有到执行阶段才会因为内部对象缺失而抛
 * "Cannot read properties of undefined (reading 'invoke')"。
 * 因此必须在调用前探测运行时内部对象。
 */
function hasTauriRuntime(): boolean {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  return Boolean(internals);
}

/** 惰性取得 Tauri invoke；运行环境缺失时抛出可读错误而非 TypeError。 */
export async function tauriInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  // 环境探测放在最前面：拿不到运行时就直接说明原因，不让底层库替我们抛 TypeError。
  if (!hasTauriRuntime()) {
    throw new Error("Tauri runtime 不可用：请在 Tauri 窗口内运行，而非普通浏览器标签页");
  }
  if (cachedInvoke === undefined) {
    const mod = (await import("@tauri-apps/api/core")) as { invoke?: TauriInvoke };
    // 双保险：导入成功但导出缺失时也给出可读原因。
    if (typeof mod.invoke !== "function") {
      throw new Error("Tauri runtime 不可用：@tauri-apps/api/core 未导出 invoke");
    }
    cachedInvoke = mod.invoke;
  }
  return cachedInvoke<T>(command, args);
}

/**
 * 带超时的 Promise 竞赛：超时即拒绝，避免界面永久转圈。
 * 放在 REST 客户端模块里，会话列表与服务端状态两处数据源共用同一实现。
 */
export async function withTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(() => reject(new Error(`request timed out after ${timeoutMs}ms`)), timeoutMs);
      }),
    ]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

/** teamserver 基础地址的默认值：本地 teamserver 默认监听 https://127.0.0.1:50000。 */
export const DEFAULT_BASE_URL = "https://127.0.0.1:50000";

/** localStorage 键名：持久化连接配置，避免每次开窗口都要重填。 */
export const CONNECTION_STORAGE_KEY = "smartlink.connection";

/** 连接配置：base_url + api_key + 证书指纹与 Rust 侧 ServerConfig 一一对应。 */
export interface ServerConnection {
  baseUrl: string;
  apiKey: string;
  /** 叶子证书 SHA-256 指纹；空串表示按系统 CA 校验证书链。 */
  certFingerprint: string;
}

/** 默认连接配置：取 profile profiles/havoc.yaotl 中 Api 块的测试 key。 */
export const DEFAULT_CONNECTION: ServerConnection = {
  baseUrl: DEFAULT_BASE_URL,
  apiKey: "changeme-api-key",
  certFingerprint: "",
};

/**
 * 从 localStorage 读取连接配置；不存在或解析失败时回落到默认值。
 *
 * API key 不在 localStorage 里：它由 Rust 侧写入系统凭据库，启动时通过
 * `get_connection` 取回。这里读不到 key 是正常状态，留空等 Rust 回填，
 * 绝不能拿默认 key 覆盖掉用户真实配置。
 */
export function loadConnection(): ServerConnection {
  try {
    const raw = window.localStorage.getItem(CONNECTION_STORAGE_KEY);
    if (!raw) {
      return DEFAULT_CONNECTION;
    }
    const parsed = JSON.parse(raw) as Partial<ServerConnection>;
    return {
      baseUrl: parsed.baseUrl?.trim() || DEFAULT_BASE_URL,
      apiKey: parsed.apiKey?.trim() || "",
      certFingerprint: parsed.certFingerprint?.trim() || "",
    };
  } catch {
    return DEFAULT_CONNECTION;
  }
}

/** 当前 WebView profile 里是否存过连接配置。 */
//
// 换 WebView profile、重装 WebView2 或清缓存都会让 localStorage 变空，
// 启动逻辑据此决定要不要从 Rust 侧的磁盘文件恢复，而不是直接写入默认值。
export function hasStoredConnection(): boolean {
  try {
    return window.localStorage.getItem(CONNECTION_STORAGE_KEY) !== null;
  } catch {
    return false;
  }
}

/** Rust 侧原始连接配置（serde 输出 snake_case）。 */
interface RawServerConfig {
  base_url: string;
  api_key: string;
  cert_fingerprint: string | null;
}

/**
 * 从 Rust 侧读取当前生效的连接配置。
 *
 * Rust 启动时会先读应用数据目录下的 connection.json，所以即使
 * localStorage 已被清空，这里仍能拿回用户上次保存的地址与 API Key。
 */
export async function fetchConnection(): Promise<ServerConnection | null> {
  const raw = await tauriInvoke<RawServerConfig | null>("get_connection");
  if (!raw) return null;
  return {
    baseUrl: raw.base_url,
    apiKey: raw.api_key,
    certFingerprint: raw.cert_fingerprint ?? "",
  };
}

/**
 * 把非敏感连接信息写入 localStorage，失败时静默（隐私模式下可能不可写）。
 *
 * 只写地址与证书指纹：API key 一旦落 localStorage 就等于明文落盘，
 * 任何前端注入都能读走。key 的唯一持久化位置是 Rust 侧的系统凭据库。
 */
export function saveConnection(connection: ServerConnection): void {
  try {
    window.localStorage.setItem(
      CONNECTION_STORAGE_KEY,
      JSON.stringify({ baseUrl: connection.baseUrl, certFingerprint: connection.certFingerprint }),
    );
  } catch {
    // 忽略写入失败：配置仍可用于本次会话
  }
}

/** 把连接配置同步到 Rust 侧托管状态，供 api_get 使用。 */
export async function applyConnection(connection: ServerConnection): Promise<void> {
  await tauriInvoke("save_connection", {
    config: {
      base_url: connection.baseUrl,
      api_key: connection.apiKey,
      cert_fingerprint: connection.certFingerprint || null,
    },
  });
}

/** 连接探测结果，与 Rust 侧 `ProbeResult` 一一对应（字段已转成前端驼峰命名）。 */
export interface ProbeResult {
  /** 是否连通：健康检查返回 2xx 即为 true */
  ok: boolean;
  /** HTTP 状态码；网络层失败（拒绝连接、超时）为 0 */
  status: number;
  /** 请求往返耗时，单位毫秒 */
  latencyMs: number;
  /** 成功时的健康摘要，失败时的中文原因 */
  message: string;
  /** 探测失败时读到的服务器证书指纹；读取不到时为 null */
  suggestedFingerprint: string | null;
}

/** Rust 侧原始返回形状：serde 默认输出 snake_case。 */
interface RawProbeResult {
  ok: boolean;
  status: number;
  latency_ms: number;
  message: string;
  /** Rust 侧读取服务器证书成功时回传的指纹（冒号分隔） */
  suggested_fingerprint?: string | null;
}

/**
 * 用一组临时配置探测 teamserver，不改动当前生效连接。
 *
 * 设置页「测试连接」用它：探测失败时用户仍可保留原来的可用配置。
 */
export async function probeConnection(connection: ServerConnection): Promise<ProbeResult> {
  const raw = await tauriInvoke<RawProbeResult>("probe_connection", {
    config: {
      base_url: connection.baseUrl,
      api_key: connection.apiKey,
      cert_fingerprint: connection.certFingerprint || null,
    },
  });
  return {
    ok: raw.ok,
    status: raw.status,
    latencyMs: raw.latency_ms,
    message: raw.message,
    suggestedFingerprint: raw.suggested_fingerprint ?? null,
  };
}

/**
 * 读取服务器叶子证书的 SHA-256 指纹（openssl 风格，冒号分隔）。
 *
 * 只做 TLS 握手取证书，不校验证书链、不发送业务请求；用于首次连接
 * 自签 teamserver 时把指纹填进配置。
 */
export async function fetchServerFingerprint(baseUrl: string): Promise<string> {
  return tauriInvoke<string>("fetch_server_fingerprint", { baseUrl });
}

/** sessionStorage 键名：启动时自动固定的指纹，供界面首帧提示一次。 */
export const AUTO_PINNED_FINGERPRINT_KEY = "smartlink.autoPinnedFingerprint";

/** 启动期连接自检结果：connection 是最终应生效的配置。 */
export interface ConnectionBootstrapResult {
  /** 应用启动时实际采用的连接配置 */
  connection: ServerConnection;
  /** 本次自动固定的证书指纹；null 表示无需自动固定 */
  autoPinnedFingerprint: string | null;
}

/**
 * 启动期连接自检：老版本保存的配置只有地址和密钥、没有证书指纹时，
 * 自签 teamserver 会因系统 CA 校验失败而连不上，而 reqwest 对外只暴露
 * "error sending request"，用户无法判断真正原因。
 *
 * 这里补一次 TOFU（首次使用即信任）：
 * - 已有指纹、或地址为空：原样返回，不产生任何副作用；
 * - 探测成功：说明证书可被系统 CA 校验，不需要固定指纹；
 * - 探测失败但读到了服务器叶子证书：把指纹写回 localStorage 并返回新配置。
 *
 * 指纹直接取自本次 TLS 握手，不存在放宽校验的写入；
 * 用户之后可在设置页清空指纹，退回系统 CA 校验。
 */
export async function ensureConnectionFingerprint(
  connection: ServerConnection,
): Promise<ConnectionBootstrapResult> {
  if (connection.certFingerprint || !connection.baseUrl) {
    return { connection, autoPinnedFingerprint: null };
  }
  const probe = await probeConnection(connection);
  if (probe.ok || !probe.suggestedFingerprint) {
    return { connection, autoPinnedFingerprint: null };
  }
  const pinned: ServerConnection = {
    ...connection,
    certFingerprint: probe.suggestedFingerprint,
  };
  saveConnection(pinned);
  return { connection: pinned, autoPinnedFingerprint: probe.suggestedFingerprint };
}
/**
 * 把导出的构建脚本文本写到系统下载目录，返回最终绝对路径。
 *
 * 脚本含初始化密钥，落盘位置由 Rust 侧固定为下载目录，
 * 前端不允许指定路径，避免误写到系统目录。
 */
export async function saveBuildScript(filename: string, content: string): Promise<string> {
  return tauriInvoke<string>("save_build_script", { filename, content });
}

/** 经 Rust 代理请求 teamserver 的 GET 接口，返回原始 JSON 文本。 */
export async function apiGet(path: string): Promise<string> {
  return tauriInvoke<string>("api_get", { path });
}

/** 请求 teamserver 的 GET 接口并解析为 JSON。 */
export async function apiGetJson<T>(path: string): Promise<T> {
  const text = await apiGet(path);
  return JSON.parse(text) as T;
}

/**
 * 请求 teamserver 的二进制 GET 接口，返回 base64 文本。
 *
 * 截图预览需要在渲染进程里构造 Blob；`api_get` 会把响应当 UTF-8 文本解析，
 * 直接用于 BMP/PNG 会破坏字节。base64 是 Tauri IPC 能可靠承载二进制的方式。
 */
export async function apiGetBase64(path: string): Promise<string> {
  return tauriInvoke<string>("api_get_base64", { path });
}

/**
 * 经 Rust 代理向 teamserver 发送写入类请求（POST / PUT / DELETE）。
 *
 * @param method HTTP 方法，仅接受 POST、PUT、DELETE；Rust 侧另有白名单校验。
 * @param path 接口路径，形如 `/api/v1/agents`。
 * @param body 可选 JSON 对象，缺失时不带请求体（如 DELETE）。
 * @returns 原始响应文本（2xx）；非 2xx 时 Rust 侧返回 Err，这里原样抛出。
 */
export async function apiSend(
  method: "POST" | "PUT" | "DELETE",
  path: string,
  body?: unknown,
): Promise<string> {
  return tauriInvoke<string>("api_request", {
    method,
    path,
    body: body === undefined ? null : JSON.stringify(body),
  });
}

/** 发送写入类请求并解析响应 JSON。 */
export async function apiSendJson<T>(
  method: "POST" | "PUT" | "DELETE",
  path: string,
  body?: unknown,
): Promise<T> {
  const text = await apiSend(method, path, body);
  // 空响应体（例如部分 DELETE 返回 204）时按 Null 处理，避免 JSON.parse 抛错。
  if (typeof text !== "string" || !text.trim()) {
    return null as T;
  }
  return JSON.parse(text) as T;
}

/**
 * 经 Rust 代理下载二进制接口，落盘到系统下载目录。
 *
 * 与 `api_get` 的区别：响应体按原始字节读取并写文件，不做 UTF-8 文本转换，
 * 否则可执行文件会被破坏。返回 Rust 侧报告的落盘绝对路径。
 *
 * @param path 接口路径，形如 `/api/v1/payloads/{id}/download`
 * @param filename 建议文件名；Rust 侧会清洗非法字符并处理同名冲突
 */
export async function apiDownload(path: string, filename: string): Promise<string> {
  return tauriInvoke<string>("api_download", { path, filename });
}
/** 本地目录项，字段与 Rust 侧 `LocalEntry` 一一对应（serde camelCase）。 */
export interface LocalEntry {
  /** 文件或目录名（不含路径）。 */
  name: string;
  /** 完整绝对路径，供前端直接回传。 */
  path: string;
  /** true=目录，false=文件。 */
  isDir: boolean;
  /** 文件字节数；目录固定为 0。 */
  size: number;
  /** 最后修改时间（Unix 毫秒）；取不到时为 null。 */
  modifiedMs: number | null;
}

/** 一次本地目录读取结果。 */
export interface LocalListing {
  /** 实际读取的绝对路径（已规范化）。 */
  path: string;
  /** 上一级目录；已是根目录时为 null。 */
  parent: string | null;
  /** 目录项，目录在前、文件在后。 */
  entries: LocalEntry[];
}

/** 本地文件读取结果：内容为 base64，供上传接口直接使用。 */
export interface LocalFilePayload {
  /** 文件名（不含路径）。 */
  name: string;
  /** 文件字节数。 */
  size: number;
  /** 文件内容的 base64 编码。 */
  content: string;
}

/**
 * 经 Rust 代理把二进制接口保存到指定本地目录，返回实际落盘路径。
 *
 * 与 `apiDownload` 的区别：落盘位置由调用方决定，而不是系统下载目录。
 * 文件传输页的左栏可能停在任意目录，下载必须落在用户当前浏览的位置。
 */
export async function apiDownloadTo(
  path: string,
  dir: string,
  filename: string,
): Promise<string> {
  return tauriInvoke<string>("api_download_to", { path, dir, filename });
}

/** 列出本地目录；path 为空时由 Rust 侧回落到用户主目录。 */
export async function localList(path?: string): Promise<LocalListing> {
  return tauriInvoke<LocalListing>("local_list", { path: path ?? null });
}

/** 本地文件元信息：Rust 侧 `LocalFileStat`（serde camelCase）。 */
export interface LocalFileStat {
  /** 文件名（不含路径）。 */
  name: string;
  /** 完整绝对路径。 */
  path: string;
  /** 文件字节数。 */
  size: number;
}

/** 本地文件的一个分块：Rust 侧 `LocalFileChunk`（serde camelCase）。 */
export interface LocalFileChunk {
  /** 本块在文件中的起始偏移（字节）。 */
  offset: number;
  /** 本块内容的 base64 文本。 */
  data: string;
  /** true = 已读到文件末尾，后续不应再请求下一块。 */
  eof: boolean;
}

/**
 * 读取本地文件元信息（只读 metadata，不载入内容）。
 *
 * 流式上传的第一步：必须知道总字节数才能算进度、算分块数。
 * 旧实现用 `localReadBase64` 顺带拿 size，代价是把整个文件读进内存。
 */
export async function localFileStat(path: string): Promise<LocalFileStat> {
  return tauriInvoke<LocalFileStat>("local_file_stat", { path });
}

/**
 * 按偏移读取本地文件的一块内容（base64）。
 *
 * @param path 本地文件绝对路径
 * @param offset 起始偏移，单位字节
 * @param length 本块长度，单位字节；不得超过 Rust 侧 `UPLOAD_CHUNK_BYTES`
 */
export async function localReadChunk(
  path: string,
  offset: number,
  length: number,
): Promise<LocalFileChunk> {
  return tauriInvoke<LocalFileChunk>("local_read_chunk", { path, offset, length });
}

/** 读取本地文件并编码为 base64。 */
export async function localReadBase64(path: string): Promise<LocalFilePayload> {
  return tauriInvoke<LocalFilePayload>("local_read_base64", { path });
}

/** 把 base64 内容写入本地目录，返回实际落盘路径。 */
export async function localWriteBase64(
  dir: string,
  filename: string,
  content: string,
): Promise<string> {
  return tauriInvoke<string>("local_write_base64", { dir, filename, content });
}
/**
 * 用 operator 账号密码登录 teamserver，换取 session token。
 *
 * 走 `POST /auth/login`（该路由不在 API key 中间件后面），成功后返回 token。
 * 供后续需要按操作员身份审计的场景使用；普通界面操作仍走 API key。
 */
export async function login(credentials: {
  user: string;
  password: string;
}): Promise<{ token: string; user: string }> {
  const { hashPasswordSha3 } = await import("./crypto");
  return apiSendJson<{ token: string; user: string }>("POST", "/api/v1/auth/login", {
    user: credentials.user,
    // teamserver 只接受 SHA3-256 十六进制摘要，明文密码不进网络。
    password_sha3: await hashPasswordSha3(credentials.password),
  });
}

// ── 流式传输（大文件） ────────────────────────────────────────────────────────
//
// 为什么要有这一组：早先的上传走「整份文件 base64 进一个 JSON」，
// 下载走「整个响应体读进内存再写盘」，两者都受 32 MiB 上限与 10 秒超时约束。
// 现在服务端已提供分块上传会话（upload/init → chunk* → commit → status），
// Rust 侧已提供逐块写盘的流式下载，前端只差把这套窄接口封成顺手函数。

/** Rust 侧 `DownloadProgress` 事件的载荷（serde camelCase）。 */
export interface DownloadProgress {
  /** 前端生成的下载任务标识，用于把事件路由到对应传输行。 */
  taskId: string;
  /** 已写入本地磁盘的字节数。 */
  receivedBytes: number;
  /** 文件总字节数；服务端未给 Content-Length 时为 0。 */
  totalBytes: number;
  /** 完成百分比（0..=100）；总大小未知时恒为 0。 */
  percent: number;
  /** 最终落盘绝对路径；仅在 `done` 为 true 时出现。 */
  savedPath: string | null;
  /** 失败原因；仅在 `failed` 为 true 时出现。 */
  error: string | null;
  /** true = 传输成功结束。 */
  done: boolean;
  /** true = 传输失败结束。 */
  failed: boolean;
}

/**
 * 流式下载：Rust 侧逐块读响应体、逐块写盘，并按百分比广播进度。
 *
 * 返回值是命令的 Promise，但**真正的完成信号来自 `download-progress` 事件**
 * （`done: true` 时带 `savedPath`）。之所以这样设计：下载可能持续数分钟，
 * 不能靠一次 invoke 的返回驱动界面进度；调用方应改用
 * {@link downloadWithProgress} 一并拿到落盘路径。
 *
 * @param taskId 前端生成的唯一任务 id
 * @param path 接口路径，形如 `/api/v1/loot/{id}`
 * @param dir 目标本地目录
 * @param filename 建议文件名
 */
export async function apiDownloadStream(
  taskId: string,
  path: string,
  dir: string,
  filename: string,
): Promise<string> {
  return tauriInvoke<string>("api_download_stream", { taskId, path, dir, filename });
}

/** 下载进度回调的取消订阅函数。 */
export type Unsubscribe = () => void;

/**
 * 订阅 `download-progress` 事件，返回取消订阅函数。
 *
 * 放在 apiClient 里而不是页面里：Files 页与后续其它页面都要用，
 * 且事件名必须与 Rust 侧 `EVENT_DOWNLOAD_PROGRESS` 常量保持一致。
 */
export async function onDownloadProgress(
  handler: (progress: DownloadProgress) => void,
): Promise<Unsubscribe> {
  if (!hasTauriRuntime()) {
    throw new Error("Tauri runtime 不可用：请在 Tauri 窗口内运行，而非普通浏览器标签页");
  }
  const { listen } = await import("@tauri-apps/api/event");
  return listen<DownloadProgress>("download-progress", (event) => {
    handler(event.payload);
  });
}

/** `POST /agents/{id}/upload/init` 响应。 */
export interface UploadInitResult {
  /** 会话 id，后续 chunk/commit/status/cancel 都要带上。 */
  uploadId: string;
  /** 单块最大字节数。 */
  chunkSize: number;
  /** 分块总数（含收尾任务）。 */
  totalChunks: number;
  /** 已接收字节数（初始为 0）。 */
  received: number;
}

/** `POST .../chunk` 响应。 */
export interface UploadChunkResult {
  uploadId: string;
  /** 已接收字节数。 */
  received: number;
  /** 文件总字节数。 */
  totalSize: number;
  /** true = 文件已收齐，可以 commit。 */
  done: boolean;
}

/** `POST .../commit` 响应（HTTP 202）。 */
export interface UploadCommitResult {
  uploadId: string;
  /** 目标 agent（十六进制）。 */
  agentId: string;
  /** 关联 task id，可用 `/agents/{id}/output` 轮询回执。 */
  taskId: string;
  /** 已入队任务数（后台泵异步补齐，通常为 0）。 */
  queuedJobs: number;
}

/** `GET .../status` 响应。 */
export interface UploadStatusResult {
  uploadId: string;
  /** receiving / running / completed / failed / cancelled。 */
  state: string;
  /** 已接收（或已入队）字节数。 */
  received: number;
  /** 文件总字节数。 */
  totalSize: number;
  /** 已入队分块数。 */
  enqueuedChunks: number;
  /** 分块总数（含收尾任务）。 */
  totalChunks: number;
  /** 关联 task id。 */
  taskId: string | null;
  /** 失败原因。 */
  error: string | null;
  /** 远端路径。 */
  remotePath: string;
}

/** 创建分块上传会话。 */
export async function uploadInit(
  agentId: string,
  body: { remotePath: string; sizeBytes: number; localPath: string },
): Promise<UploadInitResult> {
  return apiSendJson<UploadInitResult>(
    "POST",
    `/api/v1/agents/${encodeURIComponent(agentId)}/upload/init`,
    {
      remote_path: body.remotePath,
      size_bytes: body.sizeBytes,
      local_path: body.localPath,
    },
  );
}

/** 上传一个分块。`data` 必须是 base64 文本。 */
export async function uploadChunk(
  agentId: string,
  uploadId: string,
  offset: number,
  data: string,
): Promise<UploadChunkResult> {
  return apiSendJson<UploadChunkResult>(
    "POST",
    `/api/v1/agents/${encodeURIComponent(agentId)}/upload/${encodeURIComponent(uploadId)}/chunk`,
    { offset, data },
  );
}

/** 提交上传：teamserver 立即返回 202，实际入队由后台泵异步完成。 */
export async function uploadCommit(
  agentId: string,
  uploadId: string,
): Promise<UploadCommitResult> {
  return apiSendJson<UploadCommitResult>(
    "POST",
    `/api/v1/agents/${encodeURIComponent(agentId)}/upload/${encodeURIComponent(uploadId)}/commit`,
  );
}

/** 查询上传会话状态。 */
export async function uploadStatus(
  agentId: string,
  uploadId: string,
): Promise<UploadStatusResult> {
  return apiGetJson<UploadStatusResult>(
    `/api/v1/agents/${encodeURIComponent(agentId)}/upload/${encodeURIComponent(uploadId)}/status`,
  );
}

/** 取消上传会话；teamserver 会删除临时文件并把历史标记为已取消。 */
export async function uploadCancel(agentId: string, uploadId: string): Promise<void> {
  await apiSend(
    "DELETE",
    `/api/v1/agents/${encodeURIComponent(agentId)}/upload/${encodeURIComponent(uploadId)}`,
  );
}

/** 单条传输历史记录，字段与 teamserver `TransferRecord` 对齐。 */
export interface TransferHistoryItem {
  /** 服务端自增 id；用于去重与删除。 */
  id: number;
  /** agent 数字 id。 */
  agentId: number;
  /** upload / download。 */
  direction: string;
  /** 本机路径。 */
  localPath: string;
  /** 目标机路径。 */
  remotePath: string;
  /** 文件总字节数。 */
  sizeBytes: number | null;
  /** 已传输字节数。 */
  transferredBytes: number | null;
  /** pending / running / success / failed / cancelled。 */
  status: string;
  /** 失败或取消原因。 */
  error: string | null;
  /** 关联 task id。 */
  taskId: string | null;
  /** 操作员标识。 */
  operator: string | null;
  /** 创建时间（RFC3339）。 */
  createdAt: string;
  /** 结束时间（RFC3339）；未结束为 null。 */
  finishedAt: string | null;
}

/** 服务端传输历史分页响应。 */
export interface TransferHistoryPage {
  items: TransferHistoryItem[];
  total: number;
  limit: number;
  offset: number;
}

/**
 * 读取服务端传输历史。
 *
 * 这是「真实数据」来源：本地 localStorage 只作为服务端不可用时的兜底，
 * 两者按 `id` 去重后合并，保证同一任务不会在界面上出现两行。
 */
export async function transferHistory(limit = 200): Promise<TransferHistoryPage> {
  return apiGetJson<TransferHistoryPage>(`/api/v1/transfers?limit=${limit}`);
}

/** 清空服务端传输历史，返回删除行数。 */
export async function clearTransferHistory(): Promise<number> {
  const result = await apiSendJson<{ deleted: number }>("DELETE", "/api/v1/transfers");
  return result.deleted;
}
