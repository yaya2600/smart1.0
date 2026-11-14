// 脚本页的目标会话数据源。
//
// 只走 agent_list 这一条 Tauri 命令（lib/commands.ts 的 agentList），
// 不碰旧的 REST 客户端：页面只关心「谁可以接收脚本」，
// 因此这里把响应裁剪成最小结构，避免把首页那套完整会话字段搬进来。
//
// 为什么不复用首页的 useSessions：
// 1. 首页会话结构包含大量脚本页用不到的字段（进程路径、注入状态等）；
// 2. 脚本页的轮询节奏更慢，复用会把首页的刷新频率一起带过来；
// 3. 这里需要在映射阶段就判断 agent 家族，决定下拉框是否可执行。
//
// 失败策略：拉取失败时保留上一次成功列表，只更新 error 文案。
// 这样网络抖动不会让正在执行的用户丢失目标选择。

import { useCallback, useEffect, useRef, useState } from "react";
import { agentList, withTimeout } from "../../lib/commands";
import { toAgentKind, toShortId } from "../../lib/sessionMapper";
import type { AgentKind, SessionStatus } from "../../lib/sessionTypes";

/** 会话列表轮询间隔，单位毫秒；脚本页不需要秒级刷新。 */
const REFRESH_INTERVAL_MS = 15_000;

/** 单次 agent_list 超时，单位毫秒；超时后保留上一次成功结果。 */
const REQUEST_TIMEOUT_MS = 8_000;

/** 脚本页可用的目标会话最小字段集。 */
export interface ScriptSessionTarget {
  /** 8 位十六进制短 ID（小写展示、下发时转大写） */
  id: string;
  /** 主机名 */
  host: string;
  /** Agent 家族，决定是否允许下发 */
  agent: AgentKind;
  /** 系统版本串，Linux 关键字用于禁用下发 */
  os: string;
  /** 会话状态：active=在线，sleep=休眠 */
  status: SessionStatus;
}

/** agent_list 单条记录的松散形态：新旧字段名都要认。 */
type RawAgentRecord = Record<string, unknown>;

/** 判断任意值是否为普通对象。 */
function isRecord(value: unknown): value is RawAgentRecord {
  return typeof value === "object" && value !== null;
}

/** 按候选键名依次取字符串；缺失或非字符串时返回空串。 */
function readString(record: RawAgentRecord, ...keys: string[]): string {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "string") return value;
  }
  return "";
}

/** 按候选键名依次取有限数字；缺失或非法时返回 null。 */
function readNumber(record: RawAgentRecord, ...keys: string[]): number | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
    if (typeof value === "string" && value.trim() !== "") {
      const parsed = Number(value);
      if (Number.isFinite(parsed)) return parsed;
    }
  }
  return null;
}

/** 按候选键名依次取布尔；缺失时按 false。 */
function readBoolean(record: RawAgentRecord, ...keys: string[]): boolean {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "boolean") return value;
  }
  return false;
}

/**
 * 从 agent_list 响应中取出记录数组。
 *
 * 兼容三种历史形态：裸数组、{ agents: [...] }、{ items: [...] }。
 * 结构不认识时返回空数组，让页面显示「无可用会话」而不是崩溃。
 */
function extractAgents(raw: unknown): RawAgentRecord[] {
  if (Array.isArray(raw)) return raw.filter(isRecord);
  if (isRecord(raw)) {
    for (const key of ["agents", "items", "data"]) {
      const value = raw[key];
      if (Array.isArray(value)) return value.filter(isRecord);
    }
  }
  return [];
}

/** 拼装展示用系统版本串；Phantom 直接标 Linux。 */
function composeOsLabel(
  agent: AgentKind,
  version: string,
  arch: string,
  build: number | null,
): string {
  if (agent === "Phantom") return "Linux";
  const base = version.trim() || "Unknown";
  // Windows 的 build 号是补丁级别，追加在版本号后更利于判断
  const withBuild = build !== null && build > 0 ? `${base} ${build}` : base;
  return arch.trim() ? `${withBuild} (${arch.trim()})` : withBuild;
}

// 映射规则补充说明：
// - 字段兼容：AgentID / Hostname 等 PascalCase 是当前后端返回，
//   camelCase 与 snake_case 是历史版本留下的候选名，按顺序取第一个可用值；
// - 缺少可用 ID 的记录直接丢弃，因为无法作为 agent_exec 的目标；
// - 系统版本串只用于展示与 Linux 判定，Phantom 直接标 Linux，不拼接版本。
//
/**
 * 把一条 agent_list 记录映射成脚本页目标。
 *
 * @param raw 原始记录，字段可能是 PascalCase 或 camelCase
 * @returns 目标会话；缺少可用 ID 时返回 null
 */
export function mapAgentToTarget(raw: RawAgentRecord): ScriptSessionTarget | null {
  const numericId = readNumber(raw, "AgentID", "agentId", "agent_id");
  const id = numericId !== null ? toShortId(numericId) : readString(raw, "AgentID", "id").trim();
  if (!id) return null;
  const processName = readString(raw, "ProcessName", "processName");
  const agent = toAgentKind(readString(raw, "AgentType", "agentType") || undefined, processName);
  const os = composeOsLabel(
    agent,
    readString(raw, "OSVersion", "osVersion"),
    readString(raw, "OSArch", "osArch"),
    readNumber(raw, "OSBuild", "osBuild"),
  );
  return {
    id,
    host: readString(raw, "Hostname", "hostname") || id,
    agent,
    os,
    status: readBoolean(raw, "Active", "active") ? "active" : "sleep",
  };
}

/** 过滤 null 的类型守卫，供 map 结果收敛。 */
function isTarget(value: ScriptSessionTarget | null): value is ScriptSessionTarget {
  return value !== null;
}

/** 把任意抛出值收敛成一句可读文本。 */
function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * 会话列表 hook：定时拉取 + 页面可见性联动。
 *
 * @returns 目标会话、最近一次错误、手动刷新函数
 */
export function useAgentSessions(): {
  sessions: ScriptSessionTarget[];
  error: string | null;
  refresh: () => Promise<void>;
} {
  // 目标会话列表：只保留脚本页需要的五个字段，按 agent_list 顺序
  const [sessions, setSessions] = useState<ScriptSessionTarget[]>([]);
  const [error, setError] = useState<string | null>(null);
  // 组件卸载后禁止再写 state
  const mountedRef = useRef(true);
  // 防止轮询与手动刷新叠加发出重复请求
  const inFlightRef = useRef(false);

  /**
   * 拉取一次会话列表。
   *
   * 三层保护：
   * 1. inFlightRef：手动刷新与定时轮询不会叠加发请求；
   * 2. withTimeout：后端卡住时 8 秒后放弃，避免轮询永久挂起；
   * 3. mountedRef：组件卸载后不再写 state，防止 React 警告。
   *
   * 失败时不清空 sessions：保留旧目标比清空更安全，
   * 用户正在输入脚本时不会因为一次网络抖动丢失选择。
   */
  const refresh = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    try {
      const raw = await withTimeout(agentList<unknown>(), REQUEST_TIMEOUT_MS);
      if (!mountedRef.current) return;
      setSessions(extractAgents(raw).map(mapAgentToTarget).filter(isTarget));
      setError(null);
    } catch (err) {
      if (!mountedRef.current) return;
      setError(describeError(err));
    } finally {
      inFlightRef.current = false;
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    let timer: ReturnType<typeof setInterval> | undefined;

    const startPolling = () => {
      if (timer !== undefined) return;
      timer = setInterval(() => {
        void refresh();
      }, REFRESH_INTERVAL_MS);
    };
    const stopPolling = () => {
      if (timer === undefined) return;
      clearInterval(timer);
      timer = undefined;
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void refresh();
        startPolling();
      } else {
        stopPolling();
      }
    };

    void refresh();
    startPolling();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      mountedRef.current = false;
      stopPolling();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [refresh]);

  return { sessions, error, refresh };
}