// 会话总览的卡片视图：每台主机一张 16:9 媒体卡（最新屏幕截图 / Linux shell 预览 / 图标占位），
// 图下只显示一行 IP（无 IP 回退主机名）。默认一行 4 张，窄屏自动降列。
// 交互与列表行一致：单击改选区（Ctrl / Shift 多选）、右键复用同一菜单、远程目标双击或回车连接。
import type { MouseEvent as ReactMouseEvent } from "react";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget } from "../../lib/remoteApi";
import type { BatchSelection } from "../../lib/useBatchSelection";
import { cn } from "../../lib/utils";
import { IconMonitor, IconTerminal } from "../../components/icons";
import { EmptyStateBlock, type EmptyStateView } from "./EmptyState";
import { useOverviewThumbnails } from "./useOverviewThumbnails";
import { remoteThumbKey } from "../../lib/remoteThumbnails";

/** 卡片视图入参：与表格视图共用同一套筛选/分页/选区结果。 */
export interface OverviewCardsProps {
  /** 当前页的 Agent 会话 */
  paged: SessionRecord[];
  /** 命中筛选的远程目标（不参与分页） */
  targets: RemoteTarget[];
  /** 批量选区状态与操作 */
  selection: BatchSelection;
  /** 当前高亮的会话 id */
  selectedId: string | null;
  /** 双击 / 回车打开 Agent 工作台 */
  onOpenAgent?: (row: SessionRecord) => void;
  /** 正在发起连接的目标 id */
  connectingId: number | null;
  /** 双击 / 回车就地连接远程目标 */
  onConnectRemote: (target: RemoteTarget) => void;
  /** 会话加载错误原文（空态 title 提示用） */
  error: string | null;
  /** 空态内容 */
  emptyState: EmptyStateView;
  /** 是否显示空态 */
  isEmpty: boolean;
  /** Agent 卡片右键 */
  onContextRow?: (row: SessionRecord, event: ReactMouseEvent) => void;
  /** 远程目标卡片右键 */
  onContextRemote?: (target: RemoteTarget, event: ReactMouseEvent) => void;
  /** 外部刷新信号：工作台开关等场景变化时重新读取最新缩略图 */
  refreshToken?: string | number;
  /** 当前卡片视图是否可见（工作台覆盖时暂停 300 秒刷新与取图） */
  active?: boolean;
}

/** 卡片容器公共样式：选中/多选共用浅品牌底 + 品牌描边。 */
const CARD_BASE =
  "relative flex min-w-0 flex-col overflow-hidden rounded-md border border-line bg-surface cursor-pointer transition-colors hover:border-line-strong hover:bg-surface-2 focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-primary";
const CARD_ACTIVE = "border-primary bg-accent-soft hover:bg-accent-soft hover:border-primary";

/** 协议角标：只有远程目标卡片显示，覆在媒体左上角。 */
function ProtocolTag({ protocol }: { protocol: RemoteTarget["protocol"] }) {
  return (
    <span className="absolute left-1.5 top-1.5 rounded border border-line bg-surface/90 px-1.5 py-0.5 text-[10px] font-semibold leading-none text-text-2 font-mono">
      {protocol === "ssh" ? "SSH" : "RDP"}
    </span>
  );
}

/** 媒体区：截图 > Linux shell 预览 > 图标占位。 */
function CardMedia({
  screenshot,
  shellLines,
  fallbackIcon,
  badge,
  statusDot,
}: {
  screenshot?: string;
  shellLines?: string[];
  fallbackIcon: "monitor" | "terminal";
  badge?: RemoteTarget["protocol"];
  statusDot?: "active" | "sleep";
}) {
  const FallbackIcon = fallbackIcon === "terminal" ? IconTerminal : IconMonitor;
  return (
    <div className="relative aspect-video w-full flex-none overflow-hidden border-b border-line bg-surface-2">
      {screenshot ? (
        <img
          src={screenshot}
          alt=""
          className="h-full w-full object-cover"
          loading="lazy"
          draggable={false}
        />
      ) : shellLines && shellLines.length > 0 ? (
        <div className="flex h-full w-full flex-col justify-center gap-0.5 overflow-hidden bg-navy px-2.5 py-2 font-mono text-[10px] leading-[1.45] text-[var(--on-stage)]">
          {shellLines.map((line, index) => (
            <div key={index} className={line.startsWith("$ ") ? "truncate opacity-95" : "truncate opacity-65"}>
              {line}
            </div>
          ))}
        </div>
      ) : (
        <div className="grid h-full w-full place-items-center text-text-3">
          <FallbackIcon className="size-8" />
        </div>
      )}
      {badge ? <ProtocolTag protocol={badge} /> : null}
      {statusDot ? (
        <span
          className={cn(
            "absolute right-2 top-2 size-2 rounded-full ring-2 ring-surface",
            statusDot === "active" ? "bg-success" : "bg-warning",
          )}
          aria-hidden="true"
        />
      ) : null}
    </div>
  );
}

/** 图下唯一一行文字：优先 IP，缺失时回退主机名。 */
function cardLabel(agent: SessionRecord): string {
  const ip = agent.ip?.trim() ?? "";
  return ip && ip !== "--" ? ip : agent.host;
}

/** 渲染卡片网格与空态。 */
export function OverviewCards({
  paged,
  targets,
  selection,
  selectedId,
  onOpenAgent,
  connectingId,
  onConnectRemote,
  error,
  emptyState,
  isEmpty,
  onContextRow,
  onContextRemote,
  refreshToken,
  active = true,
}: OverviewCardsProps) {
  const { screenshots, shellLines, remoteScreenshots } = useOverviewThumbnails(
    paged,
    targets,
    !isEmpty && active,
    refreshToken,
  );

  return (
    <div
      className={cn("table-wrap", isEmpty && "is-empty")}
      onKeyDown={(event) => {
        if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a") {
          event.preventDefault();
          selection.toggleAll();
        }
      }}
    >
      {!isEmpty ? (
        <div className="grid grid-cols-4 gap-3 p-3 content-start max-[1100px]:grid-cols-3 max-[820px]:grid-cols-2 max-[560px]:grid-cols-1">
          {paged.map((row) => {
            const picked = selection.selected.has(row.id);
            const selected = row.id === selectedId;
            const label = cardLabel(row);
            const isLinux = row.agent === "Phantom" || /linux|ubuntu/i.test(row.os);
            return (
              <article
                key={`agent-${row.id}`}
                className={cn(CARD_BASE, (selected || picked) && CARD_ACTIVE)}
                tabIndex={0}
                aria-label={`会话 ${row.id}，主机 ${row.host}，IP ${row.ip}，${row.status === "active" ? "活跃" : "休眠"}`}
                aria-selected={picked}
                data-agent={row.agent}
                data-os={row.os}
                data-status={row.status}
                onClick={(event) => selection.toggleRow(row.id, event.ctrlKey || event.metaKey, event.shiftKey)}
                onDoubleClick={onOpenAgent ? () => onOpenAgent(row) : undefined}
                onKeyDown={
                  onOpenAgent
                    ? (event) => {
                        if (event.key === "Enter" || event.key === " ") {
                          event.preventDefault();
                          onOpenAgent(row);
                        }
                      }
                    : undefined
                }
                onContextMenu={onContextRow ? (event) => onContextRow(row, event) : undefined}
              >
                <CardMedia
                  screenshot={screenshots[row.id]}
                  shellLines={shellLines[row.id]}
                  fallbackIcon={isLinux ? "terminal" : "monitor"}
                  statusDot={row.status}
                />
                <div
                  className={cn(
                    "truncate px-2 py-1.5 text-center text-xs font-medium font-mono",
                    selected || picked ? "text-accent-strong" : "text-text",
                  )}
                  title={label}
                >
                  {label}
                </div>
              </article>
            );
          })}

          {targets.map((target) => {
            const pickKey = `remote-${target.id}`;
            const picked = selection.selected.has(pickKey);
            const busy = connectingId === target.id;
            const label = target.host;
            return (
              <article
                key={pickKey}
                className={cn(CARD_BASE, picked && CARD_ACTIVE, busy && "opacity-75")}
                tabIndex={0}
                aria-label={`${target.protocol === "ssh" ? "SSH" : "RDP"} 目标 ${target.host}:${target.port}`}
                aria-selected={picked}
                aria-busy={busy}
                onClick={(event) => selection.toggleRow(pickKey, event.ctrlKey || event.metaKey, event.shiftKey)}
                onDoubleClick={() => onConnectRemote(target)}
                onContextMenu={onContextRemote ? (event) => onContextRemote(target, event) : undefined}
                onKeyDown={(event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    onConnectRemote(target);
                  }
                }}
              >
                <CardMedia
                  screenshot={remoteScreenshots[remoteThumbKey(target.protocol, target.host, target.port)]}
                  fallbackIcon={target.protocol === "ssh" ? "terminal" : "monitor"}
                  badge={target.protocol}
                />
                <div
                  className={cn(
                    "truncate px-2 py-1.5 text-center text-xs font-medium font-mono",
                    picked ? "text-accent-strong" : "text-text",
                  )}
                  title={target.host}
                >
                  {label}
                </div>
              </article>
            );
          })}
        </div>
      ) : null}

      <EmptyStateBlock state={emptyState} error={error} />
    </div>
  );
}
