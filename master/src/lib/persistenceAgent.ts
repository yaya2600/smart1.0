//! Phantom 开机自启命令（3000）的前端封装。
//!
//! 协议来源：agent/phantom/src/command/persist.rs
//! - CommandID = 3000（`DemonCommand::CommandPersist`）；
//! - 载荷小端序：`[method: u32][op: u32][command_len: i32][command: utf8]`；
//! - method=1 表示 crontab，op=0 安装、op=1 删除；
//! - 安装时 command 必须给出可执行文件路径，Phantom 会写成
//!   `@reboot <command> # smartlink`。
//!
//! 这里固定使用发行版的稳定安装路径 `/usr/local/bin/phantom`，避免指向
//! `target/...` 构建目录；`cargo clean` 后构建目录会消失，自启也就失效。
import type { SessionRecord } from "./sessionTypes.ts";
import type { AgentGateway } from "./agentApi.ts";
import { defaultAgentGateway } from "./agentApi.ts";
import type { AgentTaskQueued } from "./agentTypes.ts";

/** Phantom 持久化命令 id：`DemonCommand::CommandPersist` = 3000。 */
export const PERSIST_COMMAND_ID = "3000";

/** Phantom 的 crontab 持久化方式：对应 `PhantomPersistMethod::Cron`。 */
export const PHANTOM_PERSIST_METHOD_CRON = 1;

/** 安装自启：对应 `PhantomPersistOp::Install`。 */
export const PHANTOM_PERSIST_OP_INSTALL = 0;

/** 移除自启：对应 `PhantomPersistOp::Remove`。 */
export const PHANTOM_PERSIST_OP_REMOVE = 1;

/** 稳定安装路径 + 日志重定向；重启后由 cron 直接拉起。 */
export const PHANTOM_BOOT_COMMAND = "/usr/local/bin/phantom >/var/log/phantom.log 2>&1";

/** u32 的字节数；载荷里 method 和 op 各占 4 字节。 */
const U32_BYTES = 4;

/** 长度前缀的字节数；Rust 侧 `TaskParser::bytes` 按 i32 读取。 */
const LENGTH_PREFIX_BYTES = 4;

/** Phantom 持久化方法只支持 crontab；保留参数便于将来扩展。 */
export type PhantomPersistMethod = typeof PHANTOM_PERSIST_METHOD_CRON;

/**
 * 判断会话是否支持管理开机自启。
 *
 * 3000 只有 Phantom 实现；Demon / Archon / Specter 收到后会返回不支持。
 * 离线会话收不到任务，因此也必须排除。
 */
export function canManageBootPersistence(row: Pick<SessionRecord, "agent" | "status">): boolean {
  return row.agent === "Phantom" && row.status === "active";
}

/** 不可管理自启时的原因文案，直接用作按钮 title。 */
export function bootPersistenceUnavailableReason(
  row: Pick<SessionRecord, "agent" | "status">,
): string | null {
  if (row.agent !== "Phantom") return "仅 Phantom Agent 支持开机自启命令";
  if (row.status !== "active") return "会话休眠中，等待下次回连后再设置自启";
  return null;
}

/**
 * 构造 3000 的原始二进制载荷（零 Base64）。
 *
 * 小端写入必须与 Rust 的 `u32::from_le_bytes` / `i32::from_le_bytes` 对齐；
 * 删除操作不携带 command，因此载荷只有 8 字节。
 *
 * @param method 持久化方式，目前只支持 crontab=1
 * @param op 0=安装、1=删除
 * @param command 安装时写入 crontab 的完整命令；删除时忽略
 */
export function buildPersistPayload(
  method: number = PHANTOM_PERSIST_METHOD_CRON,
  op: number = PHANTOM_PERSIST_OP_INSTALL,
  command: string = PHANTOM_BOOT_COMMAND,
): Uint8Array {
  const commandBytes =
    op === PHANTOM_PERSIST_OP_INSTALL ? new TextEncoder().encode(command) : new Uint8Array(0);
  const bytes = new Uint8Array(
    U32_BYTES +
      U32_BYTES +
      (op === PHANTOM_PERSIST_OP_INSTALL ? LENGTH_PREFIX_BYTES + commandBytes.length : 0),
  );
  const view = new DataView(bytes.buffer);
  view.setUint32(0, method, true);
  view.setUint32(U32_BYTES, op, true);
  if (op === PHANTOM_PERSIST_OP_INSTALL) {
    view.setInt32(U32_BYTES * 2, commandBytes.length, true);
    bytes.set(commandBytes, U32_BYTES * 2 + LENGTH_PREFIX_BYTES);
  }
  return bytes;
}

/** 下发开机自启/取消自启命令（可注入 gateway，便于单测；经 `sendRaw` 直传原始字节，零 Base64）。 */
export function setBootPersistenceWith(
  gateway: AgentGateway,
  agentId: string,
  install: boolean,
  command: string = PHANTOM_BOOT_COMMAND,
): Promise<AgentTaskQueued> {
  const op = install ? PHANTOM_PERSIST_OP_INSTALL : PHANTOM_PERSIST_OP_REMOVE;
  const commandLine = install
    ? `install phantom boot persistence (cron: ${command})`
    : "remove phantom boot persistence (cron)";
  return gateway.sendRaw(
    agentId,
    Number(PERSIST_COMMAND_ID),
    buildPersistPayload(PHANTOM_PERSIST_METHOD_CRON, op, command),
    commandLine,
  );
}

/** 生产环境封装：向一个 Phantom 会话下发开机自启/取消自启命令。 */
export function setBootPersistence(
  agentId: string,
  install: boolean,
  command: string = PHANTOM_BOOT_COMMAND,
): Promise<AgentTaskQueued> {
  return setBootPersistenceWith(defaultAgentGateway, agentId, install, command);
}

/** 单个持久化方式选项（Specter Windows 7 种 / Phantom Linux 3 种）。 */
export interface AgentPersistenceOption {
  /** 3000 协议里的数字 method 码。 */
  methodId: number;
  /** 与后端 `ts_agents.persistence` 对齐的标准化 slug。 */
  slug: string;
  /** 界面展示名。 */
  label: string;
  /** 一句话说明与权限要求。 */
  description: string;
  /** 是否需要管理员/SYSTEM 令牌。 */
  requiresAdmin?: boolean;
}

/** Specter（Windows）支持的 7 种持久化方式。 */
export const SPECTER_PERSIST_OPTIONS: readonly AgentPersistenceOption[] = [
  { methodId: 1, slug: "run_key", label: "注册表 Run 键", description: "HKCU\\...\\Run，当前用户登录自动拉起" },
  { methodId: 2, slug: "startup", label: "启动文件夹", description: "写入 Startup 目录 SmartLink.cmd 脚本" },
  { methodId: 3, slug: "ps_profile", label: "PowerShell 配置", description: "写入当前用户 PowerShell Profile 标记块" },
  { methodId: 4, slug: "schtask_user", label: "计划任务（用户）", description: "用户登录触发（/sc onlogon），无需管理员" },
  { methodId: 5, slug: "schtask_system", label: "计划任务（SYSTEM）", description: "开机 SYSTEM 触发（/sc onstart），需管理员", requiresAdmin: true },
  { methodId: 6, slug: "service", label: "Windows 服务", description: "注册自启服务（SERVICE_AUTO_START），需管理员", requiresAdmin: true },
  { methodId: 7, slug: "com_hijack", label: "COM 劫持", description: "覆盖当前用户 CLSID，Explorer 登录后触发" },
];

/** Phantom（Linux）支持的 3 种持久化方式。 */
export const PHANTOM_PERSIST_OPTIONS: readonly AgentPersistenceOption[] = [
  { methodId: 1, slug: "cron", label: "Crontab (@reboot)", description: "写入当前用户 crontab 开机自启项" },
  { methodId: 2, slug: "systemd_user", label: "Systemd 用户服务", description: "写入 ~/.config/systemd/user 单元" },
  { methodId: 3, slug: "shell_rc", label: "Shell RC 钩子", description: "写入 ~/.bashrc / ~/.profile 启动块" },
];

/** 返回该 Agent 家族支持的全部持久化方式；Archon 无内置持久化返回空数组。 */
export function persistenceOptionsFor(agent: SessionRecord["agent"]): readonly AgentPersistenceOption[] {
  if (agent === "Specter") return SPECTER_PERSIST_OPTIONS;
  if (agent === "Phantom") return PHANTOM_PERSIST_OPTIONS;
  return [];
}

/** 该会话当前是否允许打开持久化管理（在线且家族支持 3000 命令）。 */
export function canManageAgentPersistence(row: Pick<SessionRecord, "agent" | "status">): boolean {
  return row.status === "active" && persistenceOptionsFor(row.agent).length > 0;
}

/** 向任意支持 3000 命令的 Agent 安装或移除指定持久化方式。 */
export function manageAgentPersistence(
  agentId: string,
  methodId: number,
  install: boolean,
  command: string,
): Promise<AgentTaskQueued> {
  const op = install ? PHANTOM_PERSIST_OP_INSTALL : PHANTOM_PERSIST_OP_REMOVE;
  const label = install ? `install persistence (method=${methodId})` : `remove persistence (method=${methodId})`;
  return defaultAgentGateway.sendRaw(
    agentId,
    Number(PERSIST_COMMAND_ID),
    buildPersistPayload(methodId, op, command),
    label,
  );
}
