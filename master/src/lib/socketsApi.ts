//! SOCKS5 中继与反向端口转发的桥接层。
//!
//! 两类操作在 Rust 侧走两条不同链路，前端只需调用对应命令：
//!
//! - **SOCKS5**：监听器由 master 进程自己起在 `<绑定地址>:<port>`（默认
//!   `127.0.0.1`，可显式指定网卡），
//!   `socks_*` 命令直调 `SocketRelayManager`，不经过 agent 任务队列。
//! - **反向端口转发（rportfwd）**：真正的转发发生在 agent 上，`rportfwd_*`
//!   命令会把 CommandID=2540 的 `agent.task` 入队；本文件只做参数校验、
//!   任务体固化（单测用）与展示数据读取。
//!
//! 单测（`socketsApi.test.ts`）通过注入假 gateway 验证协议形状；默认
//! gateway 里的 `commands` 采用函数体内动态 import，node 环境不会触达 Tauri。
import type { SessionStatus } from "./sessionTypes";

/** Demon `CommandSocket` 的命令号，与 Rust `sockets.rs` 的 `SOCKET_COMMAND_ID` 一致。 */
export const SOCKET_COMMAND_ID = "2540";

/** 端口下界：0 只在 core 内部表示「让内核挑端口」，UI 不接受。 */
const PORT_MIN = 1;

/** 端口上界，即 `u16::MAX`。 */
const PORT_MAX = 65535;

/** IPv4 点分十进制固定 4 段。 */
const IPV4_SEGMENTS = 4;

/** 单个 IPv4 段的字符数上限（`255` 为 3 位）。 */
const IPV4_SEGMENT_MAX_CHARS = 3;

/** SOCKS5 监听器的默认绑定地址：仅回环。 */
export const DEFAULT_SOCKS_BIND = "127.0.0.1";

/** SOCKS5 监听地址说明：默认回环，允许显式对外开放。 */
export const SOCKS_BIND_HINT =
  "默认绑定 127.0.0.1，只有 master 本机能连；填 0.0.0.0 可让跳板 / 外部工具连入，请注意 SOCKS5 不带认证。";

/** SOCKS5 监听器一行展示数据；字段名与 Rust `socks_list` 返回一致。 */
export interface SocksServerRow {
  /** 已监听的本地端口。 */
  port: number;
  /** 本地绑定地址，形如 `127.0.0.1:1080` 或 `0.0.0.0:1080`。 */
  localAddr: string;
}

/** 反向端口转发一行展示数据；字段名与 Rust `rportfwd_list` 返回一致。 */
export interface PortFwdRow {
  /** agent 侧分配的 socket 编号，移除单条时回传。 */
  socketId: number;
  /** agent 侧拼好的可读描述，如 `0.0.0.0:8080 -> 10.10.10.61:22`。 */
  display: string;
}

/** 端口校验结果：成功带数值，失败带可直接展示的中文原因。 */
export type PortParseResult = { ok: true; value: number } | { ok: false; error: string };

/**
 * 校验并解析端口输入。
 *
 * 与 Rust `parse_port` 保持同一口径：只接受十进制整数，范围 1..=65535；
 * 首尾空白会被裁掉，方便用户直接粘贴。
 */
export function parsePort(input: string): PortParseResult {
  const trimmed = input.trim();
  if (trimmed.length === 0) {
    return { ok: false, error: "端口不能为空" };
  }
  // 只认纯数字：`+80`、`80.5`、`0x50` 都交给这里拒绝，避免与 Rust 解析结果不一致。
  if (!/^\d+$/.test(trimmed)) {
    return { ok: false, error: "端口必须是十进制整数" };
  }
  const value = Number(trimmed);
  if (value < PORT_MIN || value > PORT_MAX) {
    return { ok: false, error: `端口必须在 ${PORT_MIN}..=${PORT_MAX} 之间` };
  }
  return { ok: true, value };
}

/**
 * 判断输入是否为合法的点分十进制 IPv4 地址。
 *
 * 与 Rust `parse_ipv4` 同口径：必须四段、每段 1..=3 个数字、数值 0..=255。
 * 不做 DNS 解析，也不接受 IPv6；agent 侧的 rportfwd 解析同样只认 IPv4。
 */
export function isIpv4(input: string): boolean {
  const trimmed = input.trim();
  if (trimmed.length === 0) return false;
  const segments = trimmed.split(".");
  if (segments.length !== IPV4_SEGMENTS) return false;
  return segments.every(
    (segment) =>
      segment.length > 0 &&
      segment.length <= IPV4_SEGMENT_MAX_CHARS &&
      /^\d+$/.test(segment) &&
      Number(segment) <= 255,
  );
}

/**
 * 把会话短 id 规范成任务体里的 `DemonID` 形态。
 *
 * Rust 入队时自己写 `format!("{agent_id:08X}")`：8 位大写十六进制、无 `0x`。
 * 前端实际不拼任务体（交给 Rust），这里只用于单测固化协议形状。
 */
export function normalizeAgentId(agentId: string): string {
  const hex = agentId.trim().replace(/^0x/i, "").toUpperCase();
  return hex.padStart(8, "0");
}

/** `agent.task` 的最小任务体；与 Rust `enqueue_socket_task` 产出的字段一一对应。 */
export interface DemonTaskBody {
  /** 8 位大写十六进制 agent 编号。 */
  DemonID: string;
  /** socket 命令号，固定 2540。 */
  CommandID: string;
  /** 子命令文本：`rportfwd add` / `rportfwd remove` / `rportfwd clear`。 */
  Command: string;
  /** 子命令载荷；`clear` 不带此字段。 */
  Params?: string;
  /** 空串表示由服务端补号。 */
  TaskID: string;
}

/** 组装 `rportfwd add` 的任务体；`Params` 固定四段分号拼接。 */
export function buildRportfwdAddTask(
  agentId: string,
  bindIp: string,
  bindPort: string,
  forwardIp: string,
  forwardPort: string,
): DemonTaskBody {
  return {
    DemonID: normalizeAgentId(agentId),
    CommandID: SOCKET_COMMAND_ID,
    Command: "rportfwd add",
    Params: `${bindIp.trim()};${bindPort.trim()};${forwardIp.trim()};${forwardPort.trim()}`,
    TaskID: "",
  };
}

/** 组装 `rportfwd remove` 的任务体；`Params` 是 socket 编号的小写十六进制。 */
export function buildRportfwdRemoveTask(agentId: string, socketId: number): DemonTaskBody {
  return {
    DemonID: normalizeAgentId(agentId),
    CommandID: SOCKET_COMMAND_ID,
    Command: "rportfwd remove",
    Params: socketId.toString(16),
    TaskID: "",
  };
}

/**
 * SOCKS5 / rportfwd 的最小通道接口。
 *
 * 与 `AgentGateway` 同样的用意：业务组件只依赖这个窄接口，单测注入假实现，
 * 生产环境用下面的默认实现直调 Tauri command。
 */
export interface SocketRelayGateway {
  /** 列出该 agent 的 SOCKS5 监听器；未知 agent 返回空数组。 */
  socksList(agentId: string): Promise<SocksServerRow[]>;
  /** 在 master 本机启动 SOCKS5 监听器；`bindAddr` 缺省时绑 127.0.0.1。 */
  socksAdd(
    agentId: string,
    port: string,
    bindAddr?: string,
  ): Promise<{ message: string; port: number }>;
  /** 关闭单个 SOCKS5 监听器。 */
  socksKill(agentId: string, port: string): Promise<{ message: string }>;
  /** 关闭该 agent 的全部 SOCKS5 监听器。 */
  socksClear(agentId: string): Promise<{ message: string }>;
  /** 列出该 agent 的反向端口转发记录。 */
  rportfwdList(agentId: string): Promise<PortFwdRow[]>;
  /** 下发 `rportfwd add`。 */
  rportfwdAdd(
    agentId: string,
    bindIp: string,
    bindPort: string,
    forwardIp: string,
    forwardPort: string,
  ): Promise<{ message: string }>;
  /** 下发 `rportfwd remove`。 */
  rportfwdRemove(agentId: string, socketId: number): Promise<{ message: string }>;
  /** 下发 `rportfwd clear`。 */
  rportfwdClear(agentId: string): Promise<{ message: string }>;
}

/** 默认 gateway：真正调用时再加载 commands，避免 node 单测触达 Tauri。 */
export const defaultSocketRelayGateway: SocketRelayGateway = {
  async socksList(agentId) {
    const { socksList } = await import("./commands");
    return socksList<SocksServerRow[]>(agentId);
  },
  async socksAdd(agentId, port, bindAddr) {
    const { socksAdd } = await import("./commands");
    return socksAdd<{ message: string; port: number }>(agentId, port, bindAddr);
  },
  async socksKill(agentId, port) {
    const { socksKill } = await import("./commands");
    return socksKill<{ message: string }>(agentId, port);
  },
  async socksClear(agentId) {
    const { socksClear } = await import("./commands");
    return socksClear<{ message: string }>(agentId);
  },
  async rportfwdList(agentId) {
    const { rportfwdList } = await import("./commands");
    return rportfwdList<PortFwdRow[]>(agentId);
  },
  async rportfwdAdd(agentId, bindIp, bindPort, forwardIp, forwardPort) {
    const { rportfwdAdd } = await import("./commands");
    return rportfwdAdd<{ message: string }>(agentId, bindIp, bindPort, forwardIp, forwardPort);
  },
  async rportfwdRemove(agentId, socketId) {
    const { rportfwdRemove } = await import("./commands");
    return rportfwdRemove<{ message: string }>(agentId, socketId);
  },
  async rportfwdClear(agentId) {
    const { rportfwdClear } = await import("./commands");
    return rportfwdClear<{ message: string }>(agentId);
  },
};

/** 注入版：列出 SOCKS5 监听器。 */
export function socksListWith(gateway: SocketRelayGateway, agentId: string): Promise<SocksServerRow[]> {
  return gateway.socksList(agentId);
}

/** 注入版：启动 SOCKS5 监听器。 */
export function socksAddWith(
  gateway: SocketRelayGateway,
  agentId: string,
  port: string,
  bindAddr?: string,
): Promise<{ message: string; port: number }> {
  return gateway.socksAdd(agentId, port, bindAddr);
}

/** 注入版：关闭单个 SOCKS5 监听器。 */
export function socksKillWith(
  gateway: SocketRelayGateway,
  agentId: string,
  port: string,
): Promise<{ message: string }> {
  return gateway.socksKill(agentId, port);
}

/** 注入版：关闭全部 SOCKS5 监听器。 */
export function socksClearWith(
  gateway: SocketRelayGateway,
  agentId: string,
): Promise<{ message: string }> {
  return gateway.socksClear(agentId);
}

/** 注入版：列出反向端口转发。 */
export function rportfwdListWith(
  gateway: SocketRelayGateway,
  agentId: string,
): Promise<PortFwdRow[]> {
  return gateway.rportfwdList(agentId);
}

/** 注入版：下发 `rportfwd add`。 */
export function rportfwdAddWith(
  gateway: SocketRelayGateway,
  agentId: string,
  bindIp: string,
  bindPort: string,
  forwardIp: string,
  forwardPort: string,
): Promise<{ message: string }> {
  return gateway.rportfwdAdd(agentId, bindIp, bindPort, forwardIp, forwardPort);
}

/** 注入版：下发 `rportfwd remove`。 */
export function rportfwdRemoveWith(
  gateway: SocketRelayGateway,
  agentId: string,
  socketId: number,
): Promise<{ message: string }> {
  return gateway.rportfwdRemove(agentId, socketId);
}

/** 注入版：下发 `rportfwd clear`。 */
export function rportfwdClearWith(
  gateway: SocketRelayGateway,
  agentId: string,
): Promise<{ message: string }> {
  return gateway.rportfwdClear(agentId);
}

/** 只有在线会话才能起中继：休眠后 agent 无法建立新连接。 */
export function canRelay(row: { status: SessionStatus }): boolean {
  return row.status === "active";
}

/** 返回不能操作中继时的中文原因；在线时返回 null。 */
export function relayUnavailableReason(row: { status: SessionStatus }): string | null {
  if (canRelay(row)) return null;
  return "会话休眠中，等待下次回连后再操作中继";
}

/**
 * 把 Tauri command 抛出的错误翻译成可读文本。
 *
 * Rust 侧 `to_command_error` 形如 `INVALID_ARGS: 端口必须是十进制整数`；
 * 这里剥掉稳定错误码前缀，保留原文，避免把校验失败吞成一句「操作失败」。
 */
export function socketErrorText(error: unknown): string {
  const raw = error instanceof Error ? error.message : String(error);
  const match = /^([A-Z][A-Z0-9_]*):\s*([\s\S]*)$/.exec(raw.trim());
  return match && match[2].trim().length > 0 ? match[2].trim() : raw;
}