// 会话总览表的安装/持久化形态、延迟（Ping）与单行紧凑文案纯函数。
// 不依赖 DOM / Tauri，便于直接用 node --experimental-strip-types --test 验证。
import type { SessionRecord } from "./sessionTypes.ts";

/** 延迟阈值（毫秒）：60ms 内优秀（绿），180ms 内一般（琥珀），超过偏高（红）。 */
const LATENCY_GOOD_MAX_MS = 60;
const LATENCY_WARN_MAX_MS = 180;

/** 持久化方式 slug → 紧凑中文标签（与后端 `core/src/agents/jobs.rs` 逐项对应）。 */
export const PERSISTENCE_LABELS: Readonly<Record<string, string>> = {
  run_key: "Run键",
  startup: "启动项",
  ps_profile: "PS配置",
  schtask_user: "用户任务",
  schtask_system: "系统任务",
  service: "服务",
  com_hijack: "COM",
  cron: "Crontab",
  systemd_user: "Systemd",
  shell_rc: "ShellRC",
};

/** 单元格「进程 / 安装」微标签结构。 */
export interface InstallBadgeInfo {
  /** 紧凑展示文案，如「服务」「Crontab」「内存」「临时」「系统目录」 */
  label: string;
  /** 视觉语义档位 */
  tone: "success" | "warning" | "neutral" | "muted";
  /** 悬停完整说明 */
  detail: string;
}

/** 延迟列展示模型。 */
export interface LatencyView {
  /** 展示文本，如 `14 ms` / `超时` / `—` */
  text: string;
  /** 语义色调 */
  tone: "success" | "warning" | "danger" | "muted";
  /** 悬停明细 */
  title: string;
}

/** 把单个持久化 slug 转成中文展示名；未知值原样返回避免静默丢失。 */
export function persistenceLabel(slug: string): string {
  return PERSISTENCE_LABELS[slug] ?? slug;
}

/** 把全部持久化方式格式化为可读摘要；无记录时返回「未安装」。 */
export function formatPersistenceList(methods?: readonly string[]): string {
  if (!methods || methods.length === 0) return "未安装";
  return methods.map(persistenceLabel).join(" · ");
}

/**
 * 推导「进程 / 安装」微标签：
 * 1. 已记录持久化方式时优先显示持久化标签（柔和绿，多项附 `+N`）；
 * 2. 否则按真实 `processPath` 推断落盘位置（内存 / 临时 / 系统目录 / 用户目录）。
 */
export function describeInstallBadge(
  row: Pick<SessionRecord, "process" | "pid" | "processPath" | "persistence">,
): InstallBadgeInfo {
  const path = row.processPath?.trim() ?? "";
  const persisted = (row.persistence ?? []).filter((item) => item.trim().length > 0);
  if (persisted.length > 0) {
    const first = persistenceLabel(persisted[0]!);
    const label = persisted.length > 1 ? `${first} +${persisted.length - 1}` : first;
    return {
      label,
      tone: "success",
      detail: `已安装持久化：${formatPersistenceList(persisted)}${path ? `\n安装路径：${path}` : ""}`,
    };
  }
  if (!path) {
    return {
      label: "内存",
      tone: "muted",
      detail: `进程：${row.process} (PID ${row.pid})\n无磁盘可执行路径（内存加载）`,
    };
  }
  const lower = path.toLowerCase();
  if (
    lower.includes("\\temp\\") ||
    lower.includes("\\tmp\\") ||
    lower.startsWith("/tmp/") ||
    lower.startsWith("/var/tmp/") ||
    lower.includes("\\downloads\\") ||
    lower.includes("\\desktop\\")
  ) {
    return {
      label: "临时",
      tone: "warning",
      detail: `运行在临时/下载目录，重启或清理易丢失\n路径：${path}`,
    };
  }
  if (
    lower.startsWith("/usr/local/bin/") ||
    lower.startsWith("/usr/bin/") ||
    lower.startsWith("/opt/") ||
    lower.startsWith("c:\\programdata\\") ||
    lower.startsWith("c:\\program files\\") ||
    lower.startsWith("c:\\program files (x86)\\") ||
    lower.startsWith("c:\\windows\\")
  ) {
    return {
      label: "系统目录",
      tone: "neutral",
      detail: `安装路径：${path}`,
    };
  }
  return {
    label: "用户目录",
    tone: "neutral",
    detail: `安装路径：${path}`,
  };
}

/** 格式化延迟（Ping）显示文案与三档语义色。 */
export function formatLatency(
  rttMs: number | null | undefined,
  options: { reachable?: boolean; source?: string; offline?: boolean } = {},
): LatencyView {
  if (options.offline) {
    return { text: "—", tone: "muted", title: "会话休眠/离线，暂无实时延迟" };
  }
  if (options.reachable === false) {
    return {
      text: "超时",
      tone: "danger",
      title: `${options.source ?? "TCP 探测"}：目标端口连接超时或不可达`,
    };
  }
  if (typeof rttMs !== "number" || !Number.isFinite(rttMs) || rttMs < 0) {
    return {
      text: "—",
      tone: "muted",
      title: options.source ? `${options.source}：尚未采集到延迟` : "尚未采集到实时延迟",
    };
  }
  const rounded = Math.max(1, Math.round(rttMs));
  const tone: LatencyView["tone"] =
    rounded < LATENCY_GOOD_MAX_MS
      ? "success"
      : rounded <= LATENCY_WARN_MAX_MS
        ? "warning"
        : "danger";
  return {
    text: `${rounded} ms`,
    tone,
    title: `${options.source ?? "往返延迟"}：${rounded} ms`,
  };
}

/** 中文紧凑相对时间：消除中英混搭（如 `12s ago` → `12秒前`）。 */
export function formatChineseRelativeSeconds(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds));
  if (safe < 60) return `${safe}秒前`;
  if (safe < 3600) return `${Math.floor(safe / 60)}分前`;
  if (safe < 86400) return `${Math.floor(safe / 3600)}时前`;
  return `${Math.floor(safe / 86400)}天前`;
}

/** 把毫秒时间戳格式化为中文相对时间（供远程目标「活跃」列使用）。 */
export function formatChineseRelativeMs(timestampMs: number | null, now: number = Date.now()): string {
  if (timestampMs === null || !Number.isFinite(timestampMs)) return "未使用";
  const diffSec = Math.max(0, Math.floor((now - timestampMs) / 1000));
  return formatChineseRelativeSeconds(diffSec);
}

/** 精简主机名展示：未加域（WORKGROUP / --）不拼冗余域前缀。 */
export function formatCompactHost(host: string, domain: string): string {
  const cleanHost = host?.trim() || "—";
  const cleanDomain = domain?.trim() ?? "";
  if (
    !cleanDomain ||
    cleanDomain === "--" ||
    cleanDomain.toUpperCase() === "WORKGROUP" ||
    cleanDomain.toLowerCase() === cleanHost.toLowerCase()
  ) {
    return cleanHost;
  }
  return `${cleanDomain}\\${cleanHost}`;
}

/** 精简操作系统展示：例如 `Windows 10 19045` + `x64` → `Win10 · x64`。 */
export function formatCompactOs(os: string, arch: string): string {
  const cleanOs = (os?.trim() || "Unknown")
    .replace(/^Windows Server\s+/i, "WinSrv ")
    .replace(/^Windows\s+/i, "Win")
    .replace(/\s+\d{5}$/, "");
  const cleanArch = arch?.trim();
  return cleanArch && cleanArch !== "--" ? `${cleanOs} · ${cleanArch}` : cleanOs;
}
