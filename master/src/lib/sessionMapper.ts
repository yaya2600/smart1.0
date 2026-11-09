//! teamserver agent 记录 → 首页会话记录的映射层。
//!
//! 数据来源（证据）：`GET /api/v1/agents` 响应，字段定义见
//! teamserver/src/api/agents/read.rs 的 `ApiAgentInfo`（serde 已 rename）。
//! 目标结构：src/lib/sessionTypes.ts 的 `SessionRecord`，字段与原型
//! pic/index.html 的 data-* 属性同名，因此映射后可直接复用原有渲染与筛选逻辑。
import type { AgentKind, SessionRecord, SessionStatus } from "./sessionTypes";

/** teamserver `GET /api/v1/agents` 的单条记录。 */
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
   * 会话所属 Agent 家族：Demon / Archon / Phantom / Specter。
   *
   * 由 teamserver 依据 Archon magic、ECDH 传输标志与可执行文件路径推断，
   * 比进程名可靠（Archon 注入 notepad 时进程名是 notepad.exe）。
   * 旧版 teamserver 不返回该字段，映射层会回退到按进程名推断。
   */
  AgentType?: string;
}

/** 单个 Python 插件的运行健康度；字段见 teamserver/src/api/health.rs 的 HealthPluginEntry。 */
export interface ApiPluginHealth {
  /** 插件模块名（不含 .py） */
  name: string;
  /** 自上次成功以来连续失败次数 */
  consecutive_failures: number;
  /** 是否已因连续失败被自动禁用 */
  disabled: boolean;
}

/** 健康检查里收集失败的子系统；空数组时服务端不下发该字段。 */
export interface ApiSubsystemError {
  /** 失败的子系统：listeners / plugins */
  subsystem: string;
  /** 失败原因原文 */
  message: string;
}

/** teamserver `GET /api/v1/health` 的响应。 */
export interface ApiHealth {
  status: string;
  uptime_secs: number;
  active_operators: number;
  agents: { active: number; total: number };
  listeners: { running: number; stopped: number };
  database: string;
  plugins: { loaded: number; failed: number; disabled: number };
  /** 已加载插件的逐项运行健康度；没有插件时为空数组 */
  plugin_health?: ApiPluginHealth[];
  /**
   * 屏幕流 UDP 通告端口；旧版 teamserver 不返回该字段。
   * 取值与 teamserver/src/screen_udp.rs 的 DEFAULT_SCREEN_UDP_PORT 对应。
   */
  screen_udp_port?: number;
  /**
   * 屏幕流 UDP 通告主机（IP 或域名）；旧版 teamserver 不返回该字段，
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

/** 把 32 位 agent 编号转成 8 位小写十六进制短 ID，与 teamserver 的编号宽度一致。 */
export function toShortId(agentId: number): string {
  return (agentId >>> 0).toString(ID_RADIX).padStart(SHORT_ID_LENGTH, "0");
}

/**
 * 把服务端家族字段转成界面类型。
 *
 * 优先使用 teamserver 的精确判定；字段缺失或值不认识时（旧版服务端、
 * 手工构造的测试数据）再按进程名回退，保证历史数据仍能上色。
 */
export function toAgentKind(agentType: string | undefined, processName = ""): AgentKind {
  switch (agentType) {
    case "Demon":
    case "Archon":
    case "Phantom":
    case "Specter":
      return agentType;
    default:
      break;
  }
  const lower = processName.toLowerCase();
  if (lower.includes("phantom")) return "Phantom";
  if (lower.includes("specter")) return "Specter";
  if (lower.includes("archon")) return "Archon";
  // 其余（含 demon.exe）回落 Demon：Demon 是默认家族，也是历史数据最可能的来源
  return "Demon";
}

/**
 * 生成界面展示用的系统版本串。
 *
 * 旧版 teamserver 对 Phantom 固定上报 `Unknown`（Windows 版本映射表不认识
 * Linux 内核号），这里按 Agent 家族/POSIX 路径兜底成 `Linux`。Linux 的
 * OSBuild 是内核 patch 号，已经包含在版本串里，不能再按 Windows build 追加。
 */
export function toOsLabel(agent: ApiAgentInfo, kind: AgentKind): string {
  const version = agent.OSVersion?.trim() ?? "";
  const isLinux =
    kind === "Phantom" ||
    agent.ProcessPath?.startsWith("/") ||
    /^Linux|Ubuntu/i.test(version);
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
 * 说明：teamserver 没有「域名」独立字段时的回退、以及 OS 版本串的拼装，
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
  };
}

/** 批量转换，保持 teamserver 返回的原始顺序。 */
export function toSessionRecords(agents: ApiAgentInfo[], now: number = Date.now()): SessionRecord[] {
  return agents.map((agent) => toSessionRecord(agent, now));
}
