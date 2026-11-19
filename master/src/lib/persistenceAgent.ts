//! Phantom 开机自启命令（3000）的前端封装。
//!
//! 协议来源：agent/phantom/src/command/persist.rs
//! - CommandID = 3000（`DemonCommand::CommandPersist`）；
//! - 载荷小端序：`[method: u32][op: u32][command_len: i32][command: utf8]`；
//! - method=1 表示 crontab，op=0 安装、op=1 删除；
//! - 安装时 command 必须给出可执行文件路径，Phantom 会写成
//!   `@reboot <command> # red-cell-c2`。
//!
//! 这里固定使用发行版的稳定安装路径 `/usr/local/bin/phantom`，避免指向
//! `target/...` 构建目录；`cargo clean` 后构建目录会消失，自启也就失效。
import type { SessionRecord } from "./sessionTypes.ts";
import type { AgentGateway } from "./agentApi.ts";
import { defaultAgentGateway } from "./agentApi.ts";
import type { AgentTaskQueued, AgentTaskRequest } from "./agentTypes.ts";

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

/** 把 UTF-8 字节数组转成 base64；浏览器与 Node 都提供 btoa。 */
function base64FromBytes(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

/**
 * 构造 3000 的二进制载荷（base64）。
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
): string {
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
  return base64FromBytes(bytes);
}

/**
 * 构造 3000 任务请求体。
 *
 * `TaskID` 留空由服务端分配；`CommandLine` 只用于审计日志可读性，
 * Agent 侧只读 `PayloadBase64`。
 */
export function buildPersistTask(
  agentId: string,
  install: boolean,
  command: string = PHANTOM_BOOT_COMMAND,
): AgentTaskRequest {
  const op = install ? PHANTOM_PERSIST_OP_INSTALL : PHANTOM_PERSIST_OP_REMOVE;
  return {
    TaskID: "",
    CommandID: PERSIST_COMMAND_ID,
    CommandLine: install
      ? `install phantom boot persistence (cron: ${command})`
      : "remove phantom boot persistence (cron)",
    DemonID: agentId.toUpperCase(),
    PayloadBase64: buildPersistPayload(PHANTOM_PERSIST_METHOD_CRON, op, command),
  };
}

/** 下发开机自启/取消自启命令（可注入 gateway，便于单测）。 */
export function setBootPersistenceWith(
  gateway: AgentGateway,
  agentId: string,
  install: boolean,
  command: string = PHANTOM_BOOT_COMMAND,
): Promise<AgentTaskQueued> {
  // 命令体由 buildPersistTask 组装，gateway 只负责投递。
  return gateway.task(agentId, buildPersistTask(agentId, install, command));
}

/** 生产环境封装：向一个 Phantom 会话下发开机自启/取消自启命令。 */
export function setBootPersistence(
  agentId: string,
  install: boolean,
  command: string = PHANTOM_BOOT_COMMAND,
): Promise<AgentTaskQueued> {
  return setBootPersistenceWith(defaultAgentGateway, agentId, install, command);
}
