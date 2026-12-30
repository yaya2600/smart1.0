//! agent 记录 → 首页会话记录的映射层（v2 单进程版）。
//!
//! 数据来源（证据）：Tauri command `agent_list`。返回裸数组，每个元素是
//! `[AgentRecord, listener_name, agent_kind]` 三元组：
//! - `AgentRecord` 字段全集见 common/src/domain/agents.rs；
//! - `listener_name` 由 core 侧 join 得到，不在记录体内；
//! - `agent_kind` 是 Archon / Phantom / Specter 之一。
//! 目标结构：src/lib/sessionTypes.ts 的 `SessionRecord`，字段与原型
//! pic/index.html 的 data-* 属性同名，因此映射后可直接复用原有渲染与筛选逻辑。
import type { AgentKind, SessionRecord, SessionStatus } from "./sessionTypes";

/** `agent_list` 里 agent 记录体的结构（三元组的第一项）。 */
export interface ApiAgentInfo {
  AgentID: number;
  Active: boolean;
  Reason: string;
  Note: string;
  Hostname: string;
  Username: string;
  DomainName: string;
  ExternalIP: string;
  InternalIP: string;
  ProcessName: string;
  ProcessPath: string;
  BaseAddress: number;
  ProcessPID: number;
  ProcessTID: number;
  ProcessPPID: number;
  ProcessArch: string;
  Elevated: boolean;
  OSVersion: string;
  OSBuild: number;
  OSArch: string;
  SleepDelay: number;
  SleepJitter: number;
  KillDate: number | null;
  WorkingHours: number | null;
  FirstCallIn: string;
  LastCallIn: string;
  Listener: string;
  /**
   * 会话所属 Agent 家族：Archon / Phantom / Specter。
   *
   * v2 不放在记录体里，而是三元组的第三项；本字段仅用于把
   * `toSessionRecordsFromTriples` 合成后的临时对象接入同一套映射逻辑。
   * 缺失时回退到按进程名推断。
   */
  AgentType?: string;
  /** 扩展运行态持久化列表（来自 agent_list 第 4 项）。 */
  Persistence?: string[];
  /** 扩展运行态往返延迟（毫秒，来自 agent_list 第 4 项）。 */
  RttMs?: number | null;
  /** 扩展运行态延迟来源（kcp / tcp）。 */
  RttSource?: "kcp" | "tcp" | null;
}

/** 健康检查里收集失败的子系统；空数组时服务端不下发该字段。 */
export interface ApiSubsystemError {
  /** 失败的子系统：listeners */
  subsystem: string;
  /** 失败原因原文 */
  message: string;
}

/** 本机 Core 健康快照的响应结构。 */
export interface ApiHealth {
  status: string;
  uptime_secs: number;
  active_operators: number;
  agents: { active: number; total: number };
  listeners: { running: number; stopped: number };
  database: string;
  /**
   * 屏幕流 UDP 通告端口；旧版服务端不返回该字段。
   * 取值与 core/src/screen_udp.rs 的 DEFAULT_SCREEN_UDP_PORT 对应。
   */
  screen_udp_port?: number;
  /**
   * 屏幕流 UDP 通告主机（IP 或域名）；旧版服务端不返回该字段，
   * 空串表示只通告端口、由 agent 回落到回调地址。
   */
  screen_udp_host?: string;
  /** 子系统采集失败列表；全部正常时服务端省略该字段 */
  subsystem_errors?: ApiSubsystemError[];
}

/** 十六进制基数：agent ID 以十六进制短串展示。 */
const ID_RADIX = 16;
/** 短 ID 位数：agent ID 为 32 位无符号整数，8 位十六进制可完整表示。 */
const SHORT_ID_LENGTH = 8;

/** 把 32 位 agent 编号转成 8 位小写十六进制短 ID，与本机 Core 的编号宽度一致。 */
export function toShortId(agentId: number): string {
  return (agentId >>> 0).toString(ID_RADIX).padStart(SHORT_ID_LENGTH, "0");
}

/**
 * 把服务端家族字段转成界面类型。
 *
 * 优先使用本机 Core 的精确判定；字段缺失或值不认识时（旧版服务端、
 * 手工构造的测试数据）再按进程名回退，保证历史数据仍能上色。
 */
export function toAgentKind(agentType: string | undefined, processName = ""): AgentKind {
  switch (agentType) {
    case "Archon":
    case "Phantom":
    case "Specter":
      return agentType;
    default:
      break;
  }
  const lower = processName.toLowerCase();
  if (lower.includes("phantom")) return "Phantom";
  if (lower.includes("archon")) return "Archon";
  // 其余未知或历史记录默认归为 Specter。
  return "Specter";
}

/**
 * 生成界面展示用的系统版本串。
 *
 * 旧版服务端对 Phantom 固定上报 `Unknown`（Windows 版本映射表不认识
 * Linux 内核号），这里按 Agent 家族/POSIX 路径兜底成 `Linux`。Linux 的
 * OSBuild 是内核 patch 号，已经包含在版本串里，不能再按 Windows build 追加。
 */
export function toOsLabel(agent: ApiAgentInfo, kind: AgentKind): string {
  const version = agent.OSVersion?.trim() ?? "";
  const isLinux = kind === "Phantom" || agent.ProcessPath?.startsWith("/") || /^Linux|Ubuntu/i.test(version);
  if ((version === "" || /^Unknown$/i.test(version)) && isLinux) return "Linux";
  const label = version || "Unknown";
  return !isLinux && agent.OSBuild > 0 ? `${label} ${agent.OSBuild}` : label;
}

/** 取当前时间与给定心跳时刻的差，单位秒；解析失败返回 0。 */
export function secondsSince(isoTimestamp: string, now: number = Date.now()): number {
  const parsed = Date.parse(isoTimestamp);
  if (Number.isNaN(parsed)) return 0;
  return Math.max(0, Math.floor((now - parsed) / 1000));
}

/** 把秒数格式化成原型风格的相对时间文案，如 `12s ago` / `4m ago`。 */
export function formatRelative(seconds: number): string {
  if (seconds < 60) return `${seconds}s ago`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ago`;
  return `${Math.floor(seconds / 86400)}d ago`;
}

/** 把心跳时刻格式化成 HH:MM:SS（本地时区），用于抽屉与排序展示。 */
export function toExactTime(isoTimestamp: string): string {
  const parsed = Date.parse(isoTimestamp);
  if (Number.isNaN(parsed)) return "--:--:--";
  const date = new Date(parsed);
  const pad = (value: number) => value.toString().padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** 权限级别文案：Elevated=true → SYSTEM，否则「标准用户」。 */
export function toPermissionLabel(elevated: boolean): string {
  return elevated ? "SYSTEM" : "标准用户";
}

/**
 * agent 记录 → 会话记录。
 *
 * 说明：本机 Core 没有「域名」独立字段时的回退、以及 OS 版本串的拼装，
 * 都保持与首页原型相同的展示形态，保证 UI 观感不回退。
 */
export function toSessionRecord(agent: ApiAgentInfo, now: number = Date.now()): SessionRecord {
  // 优先内网 IP（同网段时更能反映真实拓扑），缺失时回退外网 IP。
  const ip = agent.InternalIP?.trim() || agent.ExternalIP?.trim() || "--";
  const agentKind = toAgentKind(agent.AgentType, agent.ProcessName);
  // Windows 版本串带 build，便于区分 22H2 / 23H2；Linux 走单独兜底。
  const os = toOsLabel(agent, agentKind);
  const heartbeat = secondsSince(agent.LastCallIn, now);
  const status: SessionStatus = agent.Active ? "active" : "sleep";

  return {
    id: toShortId(agent.AgentID),
    host: agent.Hostname || "--",
    domain: agent.DomainName?.trim() || "--",
    user: agent.Username || "--",
    ip,
    process: agent.ProcessName || "--",
    processPath: agent.ProcessPath || "",
    pid: agent.ProcessPID,
    os,
    arch: agent.OSArch || agent.ProcessArch || "--",
    perm: toPermissionLabel(agent.Elevated),
    sleep: agent.SleepDelay,
    jitter: agent.SleepJitter,
    heartbeat,
    heartbeatLabel: formatRelative(heartbeat),
    exact: toExactTime(agent.LastCallIn),
    status,
    agent: agentKind,
    listener: agent.Listener || "--",
    firstSeen: agent.FirstCallIn,
    ...(agent.Persistence ? { persistence: agent.Persistence } : {}),
    ...(agent.RttMs !== undefined ? { rttMs: agent.RttMs } : {}),
    ...(agent.RttSource !== undefined ? { rttSource: agent.RttSource } : {}),
  };
}

/** 批量转换，保持本机 Core 返回的原始顺序。 */
export function toSessionRecords(agents: ApiAgentInfo[], now: number = Date.now()): SessionRecord[] {
  return agents.map((agent) => toSessionRecord(agent, now));
}

/**
 * 把 `agent_list` 的元组数组转成会话记录。
 *
 * `agent_list` 返回裸数组，元素形如 `[AgentRecord, listener, kind, runtimeMeta?]`。
 * 兼容旧三元组与新四元组：第 4 项可选携带持久化列表与延迟。
 */
export function toSessionRecordsFromTriples(items: unknown[], now: number = Date.now()): SessionRecord[] {
  const records: ApiAgentInfo[] = [];
  for (const item of items) {
    if (!Array.isArray(item) || item.length < 2) continue;
    const record = item[0];
    if (typeof record !== "object" || record === null) continue;
    const listener = typeof item[1] === "string" ? item[1] : "";
    const agentType = typeof item[2] === "string" ? item[2] : undefined;
    const meta =
      item.length >= 4 && typeof item[3] === "object" && item[3] !== null
        ? (item[3] as { persistence?: unknown; rttMs?: unknown; rttSource?: unknown })
        : null;
    const persistence = Array.isArray(meta?.persistence)
      ? meta.persistence.filter((entry): entry is string => typeof entry === "string" && entry.trim().length > 0)
      : undefined;
    const rttMs =
      typeof meta?.rttMs === "number" && Number.isFinite(meta.rttMs)
        ? Math.max(0, Math.round(meta.rttMs))
        : meta?.rttMs === null
          ? null
          : undefined;
    const rttSource =
      meta?.rttSource === "kcp" || meta?.rttSource === "tcp"
        ? meta.rttSource
        : meta?.rttSource === null
          ? null
          : undefined;
    records.push({
      ...(record as ApiAgentInfo),
      Listener: listener,
      AgentType: agentType,
      ...(persistence ? { Persistence: persistence } : {}),
      ...(rttMs !== undefined ? { RttMs: rttMs } : {}),
      ...(rttSource !== undefined ? { RttSource: rttSource } : {}),
    });
  }
  return toSessionRecords(records, now);
}
