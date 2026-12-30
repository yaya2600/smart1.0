// 首页统一会话表格：8 列真单行表头 + Agent 会话行 + SSH / RDP 目标行 + 统一空态。
import type { MouseEvent as ReactMouseEvent } from "react";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget, TargetPingResult } from "../../lib/remoteApi";
import type { FilterState, SortKey } from "../../lib/sessionFilter";
import type { BatchSelection } from "../../lib/useBatchSelection";
import { cn } from "../../lib/utils";
import { IconSortArrow } from "../../components/icons";
import { SessionRow } from "../../components/SessionPanel";
import { HEADER_COLUMNS } from "./constants";
import { RemoteTargetRow } from "./RemoteTargetRow";
import { ariaSort } from "./helpers";
import { EmptyStateBlock, type EmptyStateView } from "./EmptyState";
import { Table, TableHeader, TableBody, TableRow, TableHead } from "../../components/ui/table";

/** 表格组件入参。 */
export interface OverviewTableProps {
  /** 当前筛选与排序状态（表头高亮用） */
  filter: FilterState;
  /** 点击可排序列表头 */
  toggleSort: (key: SortKey) => void;
  /** 批量选择状态与操作 */
  selection: BatchSelection;
  /** 当前页的 Agent 行 */
  paged: SessionRecord[];
  /** 命中筛选的远程目标（不参与分页，固定排在 Agent 行之后） */
  targets: RemoteTarget[];
  /** 远程目标 TCP 延迟结果（按 targetId 索引） */
  pings?: Record<number, TargetPingResult>;
  /** 当前高亮的会话 id */
  selectedId: string | null;
  /** 双击 / 回车打开 Agent 工作台 */
  onOpenAgent?: (row: SessionRecord) => void;
  /** 双击 / 回车就地连接某个远程目标 */
  onConnectRemote: (target: RemoteTarget) => void;
  /** 正在发起连接的目标 id */
  connectingId: number | null;
  /** 会话加载错误原文（空态 title 提示用） */
  error: string | null;
  /** 空态内容 */
  emptyState: EmptyStateView;
  /** 是否显示空态（整张表没有任何行时） */
  isEmpty: boolean;
  /** Agent 行右键 */
  onContextRow?: (row: SessionRecord, event: ReactMouseEvent) => void;
  /** 远程行右键 */
  onContextRemote?: (target: RemoteTarget, event: ReactMouseEvent) => void;
}

/** 排序图标尺寸类名。 */
const SORT_ICON_CLASS = "i-12 sort-ico";

/** 渲染会话表格与空态。 */
export function OverviewTable({
  filter,
  toggleSort,
  selection,
  paged,
  targets,
  pings,
  selectedId,
  onOpenAgent,
  onConnectRemote,
  connectingId,
  error,
  emptyState,
  isEmpty,
  onContextRow,
  onContextRemote,
}: OverviewTableProps) {
  return (
    <div
      className={isEmpty ? "table-wrap is-empty" : "table-wrap"}
      id="tableWrap"
      onKeyDown={(event) => {
        if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a") {
          event.preventDefault();
          selection.toggleAll();
        }
      }}
    >
      <Table className="session-table" id="sessionTable">
        <TableHeader>
          <TableRow>
            {HEADER_COLUMNS.map((col) => {
              const right = col.align === "right";
              if (col.kind === "static") {
                return (
                  <TableHead key={col.cssClass} className={cn(col.cssClass, right && "text-right")}>
                    {col.label}
                  </TableHead>
                );
              }
              return (
                <TableHead
                  key={col.key}
                  className={cn(col.cssClass, right && "text-right")}
                  aria-sort={ariaSort(col.key, filter)}
                >
                  <button
                    className={cn(
                      "th-sort",
                      filter.sortKey === col.key && "is-sorted",
                      right && "justify-end",
                    )}
                    onClick={() => toggleSort(col.key)}
                  >
                    {col.label}
                    <IconSortArrow className={SORT_ICON_CLASS} />
                  </button>
                </TableHead>
              );
            })}
          </TableRow>
        </TableHeader>
        <TableBody>
          {paged.map((row) => (
            <SessionRow
              key={row.id}
              row={row}
              selected={row.id === selectedId}
              picked={selection.selected.has(row.id)}
              onPick={selection.toggleRow}
              onOpen={onOpenAgent}
              onContextMenu={onContextRow}
            />
          ))}
          {targets.map((target) => (
            <RemoteTargetRow
              key={`remote-${target.id}`}
              target={target}
              picked={selection.selected.has(`remote-${target.id}`)}
              connectingId={connectingId}
              ping={pings?.[target.id]}
              onConnect={onConnectRemote}
              onPick={selection.toggleRow}
              onContextMenu={onContextRemote}
            />
          ))}
        </TableBody>
      </Table>

      <EmptyStateBlock state={emptyState} error={error} />
    </div>
  );
}
