//! 会话记录类型：首页、交互终端、详情抽屉共用的数据契约。
//!
//! 这些类型只描述界面需要的字段，不包含任何演示数据。
//! 字段名与 pic/index.html 原型的 data-* 属性保持同名，方便沿用原型样式。
//! 真实数据由 lib/sessionMapper.ts 从本机 Core 的会话快照映射得到。

/** 单个 Agent 家族类型：用于会话列配色与详情展示。 */
export type AgentKind = "Archon" | "Phantom" | "Specter";

/** 会话状态：active=心跳正常，sleep=等待下一次回连。 */
export type SessionStatus = "active" | "sleep";

/**
 * 会话记录：界面渲染所需的全部字段。
 *
 * 数值字段（sleep/jitter/heartbeat/pid）保持 number，排序时按数值比较；
 * exact 是心跳时刻的 HH:MM:SS，heartbeatLabel 是相对时间文案。
 */
export interface SessionRecord {
  /** 会话短 ID：8 位十六进制 agent 编号 */
  id: string;
  /** 主机名 */
  host: string;
  /** 域名或工作组名 */
  domain: string;
  /** 登录用户名 */
  user: string;
  /** Agent 回连地址 */
  ip: string;
  /** 宿主进程名 */
  process: string;
  /** 宿主进程完整路径；仅用于展示与审计，卸载流程不依赖它 */
  processPath: string;
  /** 宿主进程 PID */
  pid: number;
  /** 操作系统版本串 */
  os: string;
  /** 架构：x64 / arm64 等 */
  arch: string;
  /** 权限级别：SYSTEM / 标准用户 */
  perm: string;
  /** 睡眠间隔，单位秒 */
  sleep: number;
  /** 抖动比例，单位百分比 */
  jitter: number;
  /** 距上次心跳秒数，单位秒 */
  heartbeat: number;
  /** 心跳相对时间文案，如 12s ago */
  heartbeatLabel: string;
  /** 心跳精确时刻 HH:MM:SS */
  exact: string;
  /** 会话状态 */
  status: SessionStatus;
  /** Agent 家族 */
  agent: AgentKind;
  /** 使用的监听器名 */
  listener: string;
  /** 首次接入时间（本机 Core 原始 RFC3339 字符串） */
  firstSeen: string;
  /** 已确认安装生效的持久化方式列表（由后端 3000/3010 回调同步维护） */
  persistence?: string[];
  /** 最近观测到的往返延迟（毫秒）；无数据时为 null */
  rttMs?: number | null;
  /** 延迟来源：kcp（桌面流实时通道）/ tcp（链路采样） */
  rttSource?: "kcp" | "tcp" | null;
}
