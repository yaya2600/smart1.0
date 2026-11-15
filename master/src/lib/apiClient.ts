//! 前端侧的 Tauri command 桥接层。
//!
//! v2 起 master 与 core 同进程，会话、终端、文件、屏幕、AI 全部由
//! Tauri command 直调 `Arc<Core>`；这里只保留 Tauri invoke 惰性解析、
//! 超时封装与本地文件读写这些薄封装，不再有连接配置与通用 REST 代理。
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
