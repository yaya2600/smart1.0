// 会话总览页的单行会话组件（SessionRow）：真单行 38px 排版，全部使用 Tailwind v4 + shadcn 原语。
// 单击改选区（Ctrl 切换 / Shift 连选），双击或回车直接打开工作台，右键弹出完整菜单。
import type { MouseEvent as ReactMouseEvent } from "react";
import { Monitor, Terminal } from "lucide-react";
import type { SessionRecord } from "../lib/sessionTypes";
import {
  describeInstallBadge,
  formatChineseRelativeSeconds,
  formatCompactHost,
  formatCompactOs,
  formatLatency,
} from "../lib/sessionInstallFormat";
import { cn } from "../lib/utils";
import { Badge } from "./ui/badge";
import { TableRow, TableCell } from "./ui/table";

/** 延迟语义色调 → 柔和文字色类。 */
const LATENCY_TONE_CLASS = {
  success: "text-success",
  warning: "text-warning",
  danger: "text-danger",
  muted: "text-text-3/60",
} as const;

/** 判断是否管理员/SYSTEM 提权身份；普通用户不额外挂灰胶囊。 */
function elevatedBadge(perm: string): { label: string; tone: "danger" | "warning" } | null {
  const upper = perm.trim().toUpperCase();
  if (upper.includes("SYSTEM") || upper === "ROOT") {
    return { label: upper === "ROOT" ? "ROOT" : "SYSTEM", tone: "danger" };
  }
  if (upper.includes("ADMIN") || upper.includes("高") || upper.includes("管理")) {
    return { label: "ADMIN", tone: "warning" };
  }
  return null;
}

/**
 * 单条 Agent 会话行（8 列真单行）。
 * @param row 会话记录
 * @param selected 是否当前高亮会话
 * @param picked 是否被批量选中
 * @param onPick 单击变更选区
 * @param onOpen 双击/回车快速打开工作台
 * @param onContextMenu 右键菜单
 */
export function SessionRow({
  row,
  selected,
  picked,
  onPick,
  onOpen,
  onContextMenu,
}: {
  row: SessionRecord;
  selected: boolean;
  picked: boolean;
  onPick: (key: string, ctrl: boolean, shift: boolean) => void;
  onOpen?: (row: SessionRecord) => void;
  onContextMenu?: (row: SessionRecord, event: ReactMouseEvent) => void;
}) {
  const active = row.status === "active";
  const isLinux = row.agent === "Phantom" || /linux|ubuntu/i.test(row.os);
  const hostText = formatCompactHost(row.host, row.domain);
  const osText = formatCompactOs(row.os, row.arch);
  const permBadge = elevatedBadge(row.perm);
  const install = describeInstallBadge(row);
  const latency = formatLatency(row.rttMs, {
    offline: !active,
    source: row.rttSource === "kcp" ? "KCP 实时延迟" : row.rttSource === "tcp" ? "TCP 链路延迟" : undefined,
  });

  const classes = ["session-row"];
  if (selected) classes.push("is-selected");
  if (picked) classes.push("is-picked");

  return (
    <TableRow
      className={classes.join(" ")}
      tabIndex={0}
      aria-label={`会话 ${row.id}，主机 ${row.host}，${active ? "活跃" : "休眠"}`}
      aria-selected={picked}
      data-agent={row.agent}
      data-os={row.os}
      data-status={row.status}
      onClick={(event) => onPick(row.id, event.ctrlKey || event.metaKey, event.shiftKey)}
      onDoubleClick={onOpen ? () => onOpen(row) : undefined}
      onKeyDown={(event) => {
        if (onOpen && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          onOpen(row);
        }
      }}
      onContextMenu={onContextMenu ? (event) => onContextMenu(row, event) : undefined}
    >
      {/* 1. 会话 / 目标 */}
      <TableCell className="col-id" data-label="会话 / 目标">
        <div className="flex items-center gap-2 min-w-0">
          <span
            className={cn(
              "size-1.5 flex-none rounded-full",
              active ? "bg-success" : "bg-warning",
            )}
            aria-hidden="true"
          />
          <span className="font-mono text-xs font-medium text-text truncate" title={row.id}>
            {row.id}
          </span>
          <span className="flex-none text-[11px] text-text-3">{row.agent}</span>
        </div>
      </TableCell>

      {/* 2. 主机 */}
      <TableCell className="col-host" data-label="主机">
        <span
          className="block truncate text-[13px] font-medium text-text"
          title={row.domain && row.domain !== "--" ? `${row.domain}\\${row.host}` : row.host}
        >
          {hostText}
        </span>
      </TableCell>

      {/* 3. 身份 / 权限 */}
      <TableCell className="col-user" data-label="身份 / 权限">
        <div className="flex items-center gap-1.5 min-w-0">
          <span className="truncate text-xs text-text-2" title={`${row.user} (${row.perm})`}>
            {row.user}
          </span>
          {permBadge ? <Badge tone={permBadge.tone}>{permBadge.label}</Badge> : null}
        </div>
      </TableCell>

      {/* 4. 地址 */}
      <TableCell className="col-ip" data-label="地址">
        <span
          className="block truncate font-mono text-xs text-text-2 tabular-nums"
          title={`IP：${row.ip} · 监听器：${row.listener}`}
        >
          {row.ip}
        </span>
      </TableCell>

      {/* 5. 进程 / 安装 */}
      <TableCell className="col-procperm" data-label="进程 / 安装">
        <div className="flex items-center gap-1.5 min-w-0" title={install.detail}>
          <span className="truncate font-mono text-xs text-text-2">{row.process}</span>
          <Badge tone={install.tone}>{install.label}</Badge>
        </div>
      </TableCell>

      {/* 6. 系统 */}
      <TableCell className="col-os" data-label="系统">
        <div className="flex items-center gap-1.5 min-w-0 text-text-2" title={`${row.os} · ${row.arch}`}>
          {isLinux ? (
            <Terminal className="size-3.5 flex-none text-text-3" aria-hidden="true" />
          ) : (
            <Monitor className="size-3.5 flex-none text-text-3" aria-hidden="true" />
          )}
          <span className="truncate text-xs">{osText}</span>
        </div>
      </TableCell>

      {/* 7. 延迟（右对齐等宽） */}
      <TableCell className="col-latency text-right" data-label="延迟">
        <span
          className={cn("font-mono text-xs tabular-nums", LATENCY_TONE_CLASS[latency.tone])}
          title={latency.title}
        >
          {latency.text}
        </span>
      </TableCell>

      {/* 8. 活跃（右对齐等宽中文时间） */}
      <TableCell className="col-heartbeat text-right" data-label="活跃">
        <span
          className="font-mono text-xs text-text-2 tabular-nums"
          title={`心跳时刻 ${row.exact} · 策略 ${row.sleep}s ±${row.jitter}%`}
        >
          {formatChineseRelativeSeconds(row.heartbeat)}
        </span>
      </TableCell>
    </TableRow>
  );
}
