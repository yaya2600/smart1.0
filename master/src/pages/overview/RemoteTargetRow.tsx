// 统一列表里的远程目标行（SSH / RDP）：8 列与 Agent 会话严格同构，真单行 38px。
// 消灭历史重复的“远程目标 / SSH 直连 / SSH 登录”废话与满屏横杠；支持单击选区、双击连接、右键菜单。
import type { MouseEvent as ReactMouseEvent } from "react";
import {
  targetDisplayTitle,
  type RemoteTarget,
  type TargetPingResult,
} from "../../lib/remoteApi";
import { formatChineseRelativeMs, formatLatency } from "../../lib/sessionInstallFormat";
import { cn } from "../../lib/utils";
import { Badge } from "../../components/ui/badge";
import { TableCell, TableRow } from "../../components/ui/table";

/** 延迟色调 → 柔和文字色类。 */
const LATENCY_TONE_CLASS = {
  success: "text-success",
  warning: "text-warning",
  danger: "text-danger",
  muted: "text-text-3/60",
} as const;

/** 协议文案。 */
function protocolLabel(protocol: RemoteTarget["protocol"]): string {
  return protocol === "ssh" ? "SSH" : "RDP";
}

export interface RemoteTargetRowProps {
  /** 当前行对应的远程目标 */
  target: RemoteTarget;
  /** 是否被批量选中 */
  picked: boolean;
  /** 正在发起连接的目标 id */
  connectingId: number | null;
  /** TCP 延迟探测结果 */
  ping?: TargetPingResult;
  /** 双击 / 回车：就地打开终端 / 桌面 */
  onConnect: (target: RemoteTarget) => void;
  /** 单击：改变批量选区 */
  onPick: (key: string, ctrl: boolean, shift: boolean) => void;
  /** 右键菜单 */
  onContextMenu?: (target: RemoteTarget, event: ReactMouseEvent) => void;
}

/** 渲染一条远程目标行（8 列真单行）。 */
export function RemoteTargetRow({
  target,
  picked,
  connectingId,
  ping,
  onConnect,
  onPick,
  onContextMenu,
}: RemoteTargetRowProps) {
  const busy = connectingId === target.id;
  const pickKey = `remote-${target.id}`;
  const classes = picked ? "session-row is-remote is-picked" : "session-row is-remote";
  const latency = formatLatency(ping?.rttMs, {
    reachable: ping?.reachable,
    source: `TCP ${target.host}:${target.port}`,
  });
  const hasCred = target.credentialRef !== null;

  return (
    <TableRow
      className={classes}
      tabIndex={0}
      aria-selected={picked}
      aria-label={`${protocolLabel(target.protocol)} 目标 ${targetDisplayTitle(target)}，${target.host}:${target.port}`}
      aria-busy={busy}
      onClick={(event) => onPick(pickKey, event.ctrlKey || event.metaKey, event.shiftKey)}
      onContextMenu={onContextMenu ? (event) => onContextMenu(target, event) : undefined}
      onDoubleClick={() => onConnect(target)}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onConnect(target);
        }
      }}
    >
      {/* 1. 会话 / 目标 */}
      <TableCell className="col-id" data-label="会话 / 目标">
        <div className="flex items-center gap-2 min-w-0">
          <Badge tone={target.protocol === "ssh" ? "info" : "warning"}>
            {protocolLabel(target.protocol)}
          </Badge>
          {busy ? <span className="text-[11px] text-primary">连接中…</span> : null}
        </div>
      </TableCell>

      {/* 2. 主机 */}
      <TableCell className="col-host" data-label="主机">
        <span className="block truncate text-[13px] font-medium text-text" title={targetDisplayTitle(target)}>
          {targetDisplayTitle(target)}
        </span>
      </TableCell>

      {/* 3. 身份 / 权限 */}
      <TableCell className="col-user" data-label="身份 / 权限">
        <span className={cn("block truncate text-xs", target.username ? "text-text-2" : "text-text-3/50")}>
          {target.username || "—"}
        </span>
      </TableCell>

      {/* 4. 地址（合并端口） */}
      <TableCell className="col-ip" data-label="地址">
        <span
          className="block truncate font-mono text-xs text-text-2 tabular-nums"
          title={`${target.host}:${target.port}`}
        >
          {target.host}:{target.port}
        </span>
      </TableCell>

      {/* 5. 进程 / 安装（远程目标展示凭据就绪态） */}
      <TableCell className="col-procperm" data-label="进程 / 安装">
        <span className="inline-flex items-center gap-1.5 text-xs text-text-2">
          <span
            className={cn("size-1.5 rounded-full flex-none", hasCred ? "bg-success" : "bg-text-3/40")}
            aria-hidden="true"
          />
          <span>{hasCred ? "已存凭据" : "未存凭据"}</span>
        </span>
      </TableCell>

      {/* 6. 系统 */}
      <TableCell className="col-os" data-label="系统">
        <span className="text-xs text-text-3/50">—</span>
      </TableCell>

      {/* 7. 延迟（TCP 端口 RTT） */}
      <TableCell className="col-latency text-right" data-label="延迟">
        <span
          className={cn("font-mono text-xs tabular-nums", LATENCY_TONE_CLASS[latency.tone])}
          title={latency.title}
        >
          {latency.text}
        </span>
      </TableCell>

      {/* 8. 活跃（最近使用相对时间） */}
      <TableCell className="col-heartbeat text-right" data-label="活跃">
        <span
          className={cn(
            "font-mono text-xs tabular-nums",
            target.lastUsedAtMs === null ? "text-text-3/60" : "text-text-2",
          )}
          title={
            target.lastUsedAtMs === null
              ? "尚未连接过"
              : `最近使用：${new Date(target.lastUsedAtMs).toLocaleString()}`
          }
        >
          {formatChineseRelativeMs(target.lastUsedAtMs)}
        </span>
      </TableCell>
    </TableRow>
  );
}
