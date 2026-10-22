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
async function tauriInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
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

/** teamserver 基础地址的默认值：本地 teamserver 默认监听 https://127.0.0.1:40056。 */
export const DEFAULT_BASE_URL = "https://127.0.0.1:40056";

/** localStorage 键名：持久化连接配置，避免每次开窗口都要重填。 */
export const CONNECTION_STORAGE_KEY = "smartlink.connection";

/** 连接配置：base_url + api_key 与 Rust 侧 ServerConfig 一一对应。 */
export interface ServerConnection {
  baseUrl: string;
  apiKey: string;
}

/** 默认连接配置：取 profile profiles/havoc.yaotl 中 Api 块的测试 key。 */
export const DEFAULT_CONNECTION: ServerConnection = {
  baseUrl: DEFAULT_BASE_URL,
  apiKey: "changeme-api-key",
};

/** 从 localStorage 读取连接配置；不存在或解析失败时回落到默认值。 */
export function loadConnection(): ServerConnection {
  try {
    const raw = window.localStorage.getItem(CONNECTION_STORAGE_KEY);
    if (!raw) {
      return DEFAULT_CONNECTION;
    }
    const parsed = JSON.parse(raw) as Partial<ServerConnection>;
    return {
      baseUrl: parsed.baseUrl?.trim() || DEFAULT_BASE_URL,
      apiKey: parsed.apiKey?.trim() || DEFAULT_CONNECTION.apiKey,
    };
  } catch {
    return DEFAULT_CONNECTION;
  }
}

/** 把连接配置写入 localStorage，失败时静默（隐私模式下可能不可写）。 */
export function saveConnection(connection: ServerConnection): void {
  try {
    window.localStorage.setItem(CONNECTION_STORAGE_KEY, JSON.stringify(connection));
  } catch {
    // 忽略写入失败：配置仍可用于本次会话
  }
}

/** 把连接配置同步到 Rust 侧托管状态，供 api_get 使用。 */
export async function applyConnection(connection: ServerConnection): Promise<void> {
  await tauriInvoke("save_connection", {
    config: { base_url: connection.baseUrl, api_key: connection.apiKey },
  });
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
  if (!text.trim()) {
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
