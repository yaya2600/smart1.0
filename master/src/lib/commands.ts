//! Tauri command 桥（v2 单进程版）。
//!
//! v2 把原来的服务端进程与 master 合成一个进程：前端不再有 REST、不再有 WebSocket。
//! 所有数据都经 Tauri `invoke` 直调 Rust 侧的 `Arc<Core>`，事件经 `listen` 单向推送。
//! 因此本模块是前端唯一合法的「数据通道」，页面里禁止出现 fetch / XHR / WebSocket。
//!
//! 参数命名约定：Rust 侧 `#[tauri::command]` 默认识别 camelCase 键，
//! 所以前端传出的每个字段都必须是 camelCase（例如 `agentId`、`pageSize`、`timeoutSecs`）。

/** Tauri invoke 的签名别名：支持 JSON 参数对象或 Tauri 2 原始二进制载荷 + 请求头。 */
type TauriInvoke = <T>(
  command: string,
  args?: Record<string, unknown> | Uint8Array | ArrayBuffer,
  options?: { headers?: Record<string, string> },
) => Promise<T>;

/** 惰性缓存的 invoke 实现，避免在没有 Tauri 运行时的环境里顶层就崩掉。 */
let cachedInvoke: TauriInvoke | undefined;

/**
 * 探测 Tauri 运行时内部对象是否已注入。
 *
 * 不能只判断 invoke 是不是函数：`@tauri-apps/api` 的 invoke 只是
 * `window.__TAURI_INTERNALS__.invoke(...)` 的包装，函数本身在普通浏览器里也存在，
 * 只有真正执行时才因为内部对象缺失抛出难懂的 TypeError。先探测再调用，
 * 可以把「环境缺失」暴露成一句可读错误。
 */
function hasTauriRuntime(): boolean {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  return Boolean(internals);
}

/**
 * 全部可用命令名。新增命令必须同时改这里与 `master/src-tauri/src/commands/`，
 * 两边名字不一致时只会得到一句 "command not found"，排查成本很高。
 */
export const CMD = {
  /** 会话列表（分页）。 */
  agentList: "agent_list",
  /** 单个会话详情。 */
  agentShow: "agent_show",
  /** 下发一条命令并等待/轮询输出。 */
  agentExec: "agent_exec",
  /** 下发原始二进制载荷命令（2590/2600/2610/3000/3010，零 Base64）。 */
  agentSendRaw: "agent_send_raw",
  /** 下发完整任务体（不改写字段，截图/文件/上传下载走这里）。 */
  agentTask: "agent_task",
  /** 按游标读取 agent 输出。 */
  agentOutput: "agent_output",
  /** 终止会话或任务。 */
  agentKill: "agent_kill",
  /** 向 agent 上传本地文件（只传路径，Rust 进程内直接读盘入队，零 Base64）。 */
  agentUploadFile: "agent_upload_file",
  /** 取消指定 agent 队列中尚未派发的上传任务。 */
  agentUploadCancel: "agent_upload_cancel",
  /** 从 agent 下载文件。 */
  agentDownload: "agent_download",
  /** 列本地目录（文件视图左栏）。 */
  localFsList: "local_list",
  /** 取本地文件元信息（大小 / 修改时间）。 */
  localFsStat: "local_file_stat",
  /** listener 列表。 */
  listenerList: "listener_list",
  /** 新建 listener。 */
  listenerCreate: "listener_create",
  /** 启停 listener。 */
  listenerToggle: "listener_toggle",
  /** 整体替换 listener 配置。 */
  listenerUpdate: "listener_update",
  /** 删除 listener（运行中的会先被停止）。 */
  listenerDelete: "listener_delete",
  /** 热加载运行中 HTTPS listener 的证书链与私钥。 */
  listenerReloadTls: "listener_reload_tls",
  /** 弹出系统文件选择框挑选 TLS 证书或私钥 PEM 文件路径。 */
  listenerPickTlsFile: "listener_pick_tls_file",
  /** 导出指定 HTTPS 监听器的 PEM 证书文件到本地磁盘。 */
  listenerExportTlsCert: "listener_export_tls_cert",
  /** 构建 payload。 */
  payloadBuild: "payload_build",
  /** payload 列表。 */
  payloadList: "payload_list",
  /** 取一帧屏幕画面（FrameSink 按需取帧）。 */
  screenFrame: "screen_frame",
  /** 订阅指定 agent 的屏幕流推送（Tauri Channel 原始二进制流）。 */
  screenStreamAttach: "screen_stream_attach",
  /** 请求该 agent 立刻出关键帧（参考链断裂后恢复用）。 */
  screenKeyframe: "screen_keyframe",
  /** 查询屏幕 UDP 通道实时遥测（活跃状态、KCP RTT、丢帧与 FEC 统计）。 */
  screenStats: "screen_stats",
  /** loot 分页列表（截图 / 文件等抓取结果）。 */
  lootList: "loot_list",
  /** 单条 loot 的原始字节正文（Tauri 2 ipc::Response 直传 ArrayBuffer，零 Base64）。 */
  lootGetBytes: "loot_get_bytes",
  /** 把单条 loot 落盘到下载目录，返回绝对路径。 */
  lootSaveToDownload: "loot_save_to_download",
  /** 把单条 loot 直接落盘到指定本地目录，返回绝对路径（零 Base64）。 */
  lootSaveToDir: "loot_save_to_dir",
  /** 发起一次 AI 对话（流式 token 走 ai:token 事件）。 */
  aiRun: "ai_run",
  /** 取消进行中的 AI 对话。 */
  aiCancel: "ai_cancel",
  /** 查询一次构建任务的状态。 */
  payloadJob: "payload_job",
  /** 探测本机可构建的 agent 类型。 */
  payloadCapabilities: "payload_capabilities",
  /** 删除载荷记录与产物。 */
  payloadDelete: "payload_delete",
  /** 下载产物：Rust 内部落盘，返回绝对路径。 */
  payloadDownload: "payload_download",
  /** 知识库分页列表（关键词过滤 + 条数上限）。 */
  knowledgeList: "knowledge_list",
  /** 蒸馏一个会话，返回待确认的候选条目（不写库）。 */
  knowledgeDistill: "knowledge_distill",
  /** 批量写入候选条目，返回入库后的完整条目。 */
  knowledgeSave: "knowledge_save",
  /** 删除一条知识，返回是否真的删掉。 */
  knowledgeDelete: "knowledge_delete",
  /** 列出一个作用域下的当前有效记忆（参数 scope / scopeKey / limit）。 */
  memoryList: "memory_list",
  /** 列出某标题的历史版本链（参数 scope / scopeKey / title / limit）。 */
  memoryHistory: "memory_history",
  /** 写入一条记忆（参数 scope / scopeKey / agentId / entry / source / trust）。 */
  memoryWrite: "memory_write",
  /** 软删一条记忆（参数 scope / scopeKey / id）。 */
  memoryDelete: "memory_delete",
  /** 技能列表（名称 / 描述 / 风险 / 体积）。 */
  skillList: "skill_list",
  /** 读一个技能的 SKILL.md 全文。 */
  skillRead: "skill_read",
  /** 写一个技能（覆盖前自动留历史版本）。 */
  skillWrite: "skill_write",
  /** 软删一个技能（移入 .history，不物理清除）。 */
  skillDelete: "skill_delete",
  /** MCP 服务器列表与连接状态。 */
  mcpListServers: "mcp_list_servers",
  /** 新增或更新一个 MCP 服务器。 */
  mcpAddServer: "mcp_add_server",
  /** 移除一个 MCP 服务器。 */
  mcpRemoveServer: "mcp_remove_server",
  /** 重连并刷新 MCP 工具清单。 */
  mcpRefresh: "mcp_refresh",
  /** 进程运行状态快照（原 /api/v1/health）。 */
  serverHealth: "server_health",
  /** 列出 exe 同级 logs/ 下的 .log 文件（无参数）。 */
  logsList: "logs_list",
  /** 从字节偏移增量读取一个日志文件（参数 fileName / offset / maxBytes）。 */
  logsTail: "logs_tail",
  /** 远程目标列表（SSH / RDP，最近使用优先）。 */
  remoteListTargets: "remote_list_targets",
  /** 新建远程目标；可选同时保存口令。 */
  remoteCreateTarget: "remote_create_target",
  /** 覆盖远程目标的可编辑字段。 */
  remoteUpdateTarget: "remote_update_target",
  /** 删除远程目标并连带删除其口令。 */
  remoteDeleteTarget: "remote_delete_target",
  /** 保存 / 替换某个目标的口令。 */
  remoteSaveCredential: "remote_save_credential",
  /** 查询某个目标是否已存有口令。 */
  remoteHasCredential: "remote_has_credential",
  /** 按已存目标建一条会话（SSH / RDP），返回 sessionId。 */
  remoteOpen: "remote_open",
  /** 主动断开一条会话，幂等。 */
  remoteClose: "remote_close",
  /** 取全部会话状态快照（UI 每秒轮询）。 */
  remoteStatus: "remote_status",
  /** 写 SSH 终端输入（UTF-8 原文，不经过 Base64）。 */
  remoteSshWriteUtf8: "remote_ssh_write_utf8",
  /** 订阅 SSH PTY 原始字节推送流（Tauri Channel 二进制流）。 */
  remoteSshAttach: "remote_ssh_attach",
  /** 改 SSH PTY 尺寸。 */
  remoteSshResize: "remote_ssh_resize",
  /** RDP 键鼠事件（人工与 AI 共用同一条通道）。 */
  remoteRdpInput: "remote_rdp_input",
  /** RDP 远端桌面分辨率调整（WP-5.1 收口到 CMD 表，消除硬编码字符串）。 */
  remoteRdpResize: "remote_rdp_resize",
  /** 订阅 RDP 远端光标二进制推送流（Tauri 2 Channel 原始字节，零轮询、零 Base64）。 */
  remoteRdpPointerAttach: "remote_rdp_pointer_attach",
  /** 订阅 RDP 画面脏矩形推送（Tauri Channel 原始二进制流）。 */
  remoteRdpAttach: "remote_rdp_attach",
  /** 订阅远端剪贴板载荷（Tauri Channel：文本或已暂存文件路径列表）。 */
  remoteRdpClipboardAttach: "remote_rdp_clipboard_attach",
  /** 把本地剪贴板文本推给远端（cliprdr 文本写入）。 */
  remoteRdpClipboardSet: "remote_rdp_clipboard_set",
  /** 把本地剪贴板文件路径列表推给远端（cliprdr 文件写入）。 */
  remoteRdpClipboardSetFiles: "remote_rdp_clipboard_set_files",
  /** 订阅 RDP 声音回流（Tauri Channel 原始 PCM 二进制流）。 */
  remoteRdpAudioAttach: "remote_rdp_audio_attach",
  /** 统一读系统剪贴板（优先 Windows CF_HDROP 文件列表，其次纯文本）。 */
  systemClipboardRead: "system_clipboard_read",
  /** 读系统剪贴板纯文本（兼容既有调用点）。 */
  systemClipboardReadText: "system_clipboard_read_text",
  /** 写系统剪贴板纯文本（远端复制文本时落到操作系统剪贴板）。 */
  systemClipboardWriteText: "system_clipboard_write_text",
  /** 写系统剪贴板文件列表（远端复制文件暂存完成后写入 Windows CF_HDROP）。 */
  systemClipboardWriteFiles: "system_clipboard_write_files",
  /** SFTP：查询默认工作目录（登录用户主目录）。 */
  remoteSftpPwd: "remote_sftp_pwd",
  /** SFTP：列目录（参数 sessionId / path）。 */
  remoteSftpList: "remote_sftp_list",
  /** SFTP：按偏移读一段原始字节（Tauri 2 ipc::Response，零 Base64）。 */
  remoteSftpRead: "remote_sftp_read",
  /** SFTP：按偏移写一段原始字节（Tauri 2 ipc::Request 原始体，零 Base64）。 */
  remoteSftpWrite: "remote_sftp_write",
  /** SFTP：新建目录。 */
  remoteSftpMkdir: "remote_sftp_mkdir",
  /** SFTP：删除文件或目录（参数 sessionId / path / isDir）。 */
  remoteSftpRemove: "remote_sftp_remove",
  /** SFTP：重命名 / 移动（参数 sessionId / from / to）。 */
  remoteSftpRename: "remote_sftp_rename",
  /** SFTP：本地文件直接流式上传到远端路径（零 Base64）。 */
  remoteSftpUploadFile: "remote_sftp_upload_file",
  /** SFTP：远端文件直接流式下载到本地路径（零 Base64，原子落盘）。 */
  remoteSftpDownloadFile: "remote_sftp_download_file",
} as const;

/** 命令名联合类型，便于在包装函数上做编译期校验。 */
export type CommandName = (typeof CMD)[keyof typeof CMD];

/**
 * 统一调用入口：前端所有数据都从这里进。
 *
 * @param command 命令名，取值见 `CMD`
 * @param params 单层参数对象，键名一律 camelCase
 */
export async function call<T>(command: CommandName, params?: Record<string, unknown>): Promise<T> {
  if (!hasTauriRuntime()) {
    // 明确报出根因，而不是让底层库抛 "Cannot read properties of undefined"。
    throw new Error("Tauri runtime 不可用：请在 SmartLink 窗口内运行，而不是浏览器标签页");
  }
  if (cachedInvoke === undefined) {
    const mod = (await import("@tauri-apps/api/core")) as { invoke?: TauriInvoke };
    if (typeof mod.invoke !== "function") {
      throw new Error("Tauri runtime 不可用：@tauri-apps/api/core 未导出 invoke");
    }
    cachedInvoke = mod.invoke;
  }
  return cachedInvoke<T>(command, params);
}

/**
 * 统一原始二进制调用入口（Tauri 2 `ipc::Request` 原始体 + 请求头，零 Base64）。
 */
export async function callRaw<T>(
  command: CommandName,
  payload: Uint8Array | ArrayBuffer,
  headers: Record<string, string>,
): Promise<T> {
  if (!hasTauriRuntime()) {
    throw new Error("Tauri runtime 不可用：请在 SmartLink 窗口内运行，而不是浏览器标签页");
  }
  if (cachedInvoke === undefined) {
    const mod = (await import("@tauri-apps/api/core")) as { invoke?: TauriInvoke };
    if (typeof mod.invoke !== "function") {
      throw new Error("Tauri runtime 不可用：@tauri-apps/api/core 未导出 invoke");
    }
    cachedInvoke = mod.invoke;
  }
  const body =
    payload instanceof Uint8Array &&
    (payload.byteOffset !== 0 || payload.byteLength !== payload.buffer.byteLength)
      ? payload.slice()
      : payload;
  return cachedInvoke<T>(command, body, { headers });
}

/**
 * 带超时的 Promise 竞赛：超时即拒绝，避免界面永久转圈。
 * 屏幕取帧、会话轮询这类「可能永远不返回」的调用都必须包一层。
 */
export async function withTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(() => reject(new Error(`调用超时（${timeoutMs} ms）`)), timeoutMs);
      }),
    ]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

/** 会话列表。参数按旧 REST 的 query 语义平铺（分页 + 过滤）。 */
export function agentList<T = unknown>(params?: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.agentList, params);
}

/** 会话详情。 */
export function agentShow<T = unknown>(agentId: string): Promise<T> {
  return call<T>(CMD.agentShow, { agentId });
}

/** 下发命令。`timeoutSecs` 缺省由 Rust 侧按 30 秒兜底。 */
export function agentExec<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.agentExec, params);
}

/** 下发原始二进制载荷命令（Tauri 2 原始体，零 Base64）。 */
export function agentSendRaw<T = unknown>(
  agentId: string,
  commandId: number,
  payload: Uint8Array,
  commandLine?: string,
): Promise<T> {
  const headers: Record<string, string> = {
    "x-agent-id": agentId,
    "x-command-id": String(commandId),
  };
  if (commandLine !== undefined && commandLine.length > 0) {
    headers["x-command-line"] = encodeURIComponent(commandLine);
  }
  return callRaw<T>(CMD.agentSendRaw, payload, headers);
}

/** 下发完整任务体。参数名用 `body`，值必须是一个 JSON 对象（`object` 以兼容各类具名请求体）。 */
export function agentTask<T = unknown>(body: object): Promise<T> {
  return call<T>(CMD.agentTask, { body });
}

/** 按游标读取 agent 输出；`since` 省略时全量读取。 */
export function agentOutput<T = unknown>(id: string, since?: number): Promise<T> {
  return call<T>(CMD.agentOutput, since === undefined ? { id } : { id, since });
}

/** 终止会话或任务。 */
export function agentKill<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.agentKill, params);
}

/** 向 agent 上传本地文件（只传路径，零 Base64）。 */
export function agentUploadFile<T = unknown>(params: {
  agentId: string;
  localPath: string;
  remotePath: string;
}): Promise<T> {
  return call<T>(CMD.agentUploadFile, params);
}

/** 取消指定 agent 队列中尚未派发的上传任务。 */
export function agentUploadCancel(
  agentId: string,
  taskId: string,
): Promise<{ cancelled: boolean; removedJobs: number }> {
  return call<{ cancelled: boolean; removedJobs: number }>(CMD.agentUploadCancel, {
    agentId,
    taskId,
  });
}

/** 从 agent 下载文件。 */
export function agentDownload<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.agentDownload, params);
}

/** 列本地目录。`path` 省略时取应用可写目录。 */
export function localFsList<T = unknown>(path?: string): Promise<T> {
  return call<T>(CMD.localFsList, path === undefined ? undefined : { path });
}

/** 取本地文件元信息。 */
export function localFsStat<T = unknown>(path: string): Promise<T> {
  return call<T>(CMD.localFsStat, { path });
}

/** listener 列表。 */
export function listenerList<T = unknown>(params?: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.listenerList, params);
}

/** 新建 listener。 */
export function listenerCreate<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.listenerCreate, params);
}

/** 启停 listener。`active` 为 true 表示启动。 */
export function listenerToggle<T = unknown>(listenerId: string, active: boolean): Promise<T> {
  return call<T>(CMD.listenerToggle, { listenerId, active });
}

/** 整体替换 listener 配置。`config` 形如 `{ protocol, config: {...} }`。 */
export function listenerUpdate<T = unknown>(listenerId: string, config: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.listenerUpdate, { listenerId, config });
}

/** 删除 listener。 */
export function listenerDelete<T = unknown>(listenerId: string): Promise<T> {
  return call<T>(CMD.listenerDelete, { listenerId });
}

/** 热加载运行中 HTTPS listener 的证书；PEM 文本按原样传入。 */
export function listenerReloadTls<T = unknown>(
  listenerId: string,
  certPem: string,
  keyPem: string,
): Promise<T> {
  return call<T>(CMD.listenerReloadTls, { listenerId, certPem, keyPem });
}

/** 弹出系统文件选择框挑选 TLS 证书或私钥路径；用户取消返回 null。 */
export function listenerPickTlsFile(kind: "cert" | "key"): Promise<string | null> {
  return call<string | null>(CMD.listenerPickTlsFile, { kind });
}

/** 一键导出指定 HTTPS 监听器的 PEM 证书到本地文件（弹出另存为对话框）。 */
export function listenerExportTlsCert(
  listenerId: string,
): Promise<{ saved: boolean; path?: string }> {
  return call<{ saved: boolean; path?: string }>(CMD.listenerExportTlsCert, { listenerId });
}

/** 构建 payload。 */
export function payloadBuild<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.payloadBuild, params);
}

/** payload 列表。 */
export function payloadList<T = unknown>(params?: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.payloadList, params);
}

/** 查询指定 agent 的屏幕 UDP 传输遥测快照（含实时 RTT）。 */
export function screenStats<T = unknown>(agentId: string): Promise<T> {
  return call<T>(CMD.screenStats, { agentId });
}

/** 取一帧屏幕画面。 */
export function screenFrame<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.screenFrame, params);
}

/** 请求关键帧：只登记请求，agent 下一拍出 IDR，调用后继续按节拍拉帧。 */
export function screenKeyframe<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.screenKeyframe, params);
}

/** loot 分页列表。kind / agentId 为空白串时由 Rust 侧丢弃。 */
export function lootList<T = unknown>(params?: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.lootList, params);
}

/** 读取单条 loot 的原始字节（零 Base64）。 */
export async function lootGetBytes(id: number): Promise<Uint8Array> {
  const raw = await call<ArrayBuffer | Uint8Array>(CMD.lootGetBytes, { id });
  return raw instanceof Uint8Array ? raw : new Uint8Array(raw);
}

/** 保存单条 loot 到系统下载目录，返回绝对路径。 */
export function lootSaveToDownload<T = string>(id: number, filename?: string): Promise<T> {
  return call<T>(CMD.lootSaveToDownload, filename === undefined ? { id } : { id, filename });
}

/** 保存单条 loot 到指定本地目录，返回绝对路径。 */
export function lootSaveToDir<T = string>(id: number, dir: string, filename?: string): Promise<T> {
  return call<T>(CMD.lootSaveToDir, filename === undefined ? { id, dir } : { id, dir, filename });
}

/** 发起 AI 对话。流式 token 走 `ai:token` 事件。 */
export function aiRun<T = unknown>(params: Record<string, unknown>): Promise<T> {
  return call<T>(CMD.aiRun, params);
}

/** 取消进行中的 AI 对话。 */
export function aiCancel<T = unknown>(runId?: string): Promise<T> {
  return call<T>(CMD.aiCancel, runId === undefined ? undefined : { runId });
}

/** 查询一次构建任务的状态。 */
export function payloadJob<T = unknown>(jobId: string): Promise<T> {
  return call<T>(CMD.payloadJob, { jobId });
}

/** 探测本机可构建的 agent 类型。无参数。 */
export function payloadCapabilities<T = unknown>(): Promise<T> {
  return call<T>(CMD.payloadCapabilities);
}

/** 删除载荷记录与产物。 */
export function payloadDelete<T = unknown>(id: string): Promise<T> {
  return call<T>(CMD.payloadDelete, { id });
}

/** 下载产物：Rust 内部落盘，返回落盘绝对路径。 */
export function payloadDownload<T = string>(id: string, name?: string): Promise<T> {
  return call<T>(CMD.payloadDownload, name === undefined ? { id } : { id, name });
}

/** 知识库分页列表；query 为空串时由 Rust 侧丢弃，按更新时间倒序。 */
export function knowledgeList<T = unknown>(query?: string, limit?: number): Promise<T> {
  const params: Record<string, unknown> = {};
  if (query !== undefined) params.query = query;
  if (limit !== undefined) params.limit = limit;
  return call<T>(CMD.knowledgeList, params);
}

/** 蒸馏一个会话，返回候选条目；provider / model 缺省时由核心层选默认值。 */
export function knowledgeDistill<T = unknown>(
  sessionId: string,
  provider?: string,
  model?: string,
): Promise<T> {
  return call<T>(CMD.knowledgeDistill, { sessionId, provider, model });
}

/** 批量写入候选条目；sessionId 为 null 表示人工整理，不挂来源会话。 */
export function knowledgeSave<T = unknown>(
  sessionId: string | null,
  entries: readonly unknown[],
): Promise<T> {
  return call<T>(CMD.knowledgeSave, { sessionId, entries });
}

/** 删除一条知识；返回是否真的删掉了一条记录。 */
export function knowledgeDelete<T = boolean>(id: number): Promise<T> {
  return call<T>(CMD.knowledgeDelete, { id });
}

/** 进程运行状态快照（原 /api/v1/health）。无参数。 */
export function serverHealth<T = unknown>(): Promise<T> {
  return call<T>(CMD.serverHealth);
}

/** 列出 exe 同级 logs/ 下的日志文件；目录不存在时返回空数组。 */
export function logsList<T = unknown>(): Promise<T> {
  return call<T>(CMD.logsList);
}

/** 增量读取日志；maxBytes 省略时由后端用 256 KiB 默认值。 */
export function logsTail<T = unknown>(fileName: string, offset: number, maxBytes?: number): Promise<T> {
  return call<T>(CMD.logsTail, { fileName, offset, maxBytes });
}
