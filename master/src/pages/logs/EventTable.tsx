// 事件流表格：表头 + 可展开的数据行 + 空态 + 「跳到最新」浮层。
//
// 只负责渲染：订阅、暂停缓冲、过滤都在 Events 页。
// 点击一行展开该条事件的原始 JSON（detail），再次点击收起。
import { Fragment, type RefObject } from "react";
import { IconInbox } from "../../components/icons";
import { formatClock } from "../../lib/listenerFormat";
import type { EventRow } from "../../lib/eventFeed";
import { FAMILY_LABELS } from "./eventView";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "../../components/ui/table";
import { EmptyState } from "../../components/ui/empty-state";

import { Badge } from "../../components/ui/badge";
/** 表头列定义：顺序必须与行内 <td> 顺序一致。 */
const HEADER_COLUMNS: { className: string; label: string; align?: "right" }[] = [
  { className: "col-time", label: "时间" },
  { className: "col-family", label: "模块" },
  { className: "col-kind", label: "类型" },
  { className: "col-summary", label: "摘要" },
  { className: "col-level", label: "级别", align: "right" },
];

/** 组件的全部输入，均为 Events 页的 state 或回调。 */
export interface EventTableProps {
  /** 过滤并截断后待渲染的行 */
  rows: EventRow[];
  /** 是否还在等待首条事件（空态文案不同） */
  paused: boolean;
  /** 当前展开的行 id；null 表示全部收起 */
  expandedId: string | null;
  /** 是否跟随最新；false 时显示「跳到最新」 */
  autoFollow: boolean;
  /** 滚动容器引用：页面用它做自动跟随与跳转 */
  scrollRef: RefObject<HTMLDivElement>;
  /** 滚动回调：页面据此判断是否离开底部 */
  onScroll: () => void;
  /** 点击行：展开 / 收起该条详情 */
  onToggleRow: (id: string) => void;
  /** 点击「跳到最新」：恢复跟随并滚到底 */
  onJumpLatest: () => void;
}

export function EventTable({
  rows,
  paused,
  expandedId,
  autoFollow,
  scrollRef,
  onScroll,
  onToggleRow,
  onJumpLatest,
}: EventTableProps) {
  // 空态与表格互斥：沿用 .table-wrap.is-empty 的现有规则
  const isEmpty = rows.length === 0;

  return (
    <div
      ref={scrollRef}
      className={isEmpty ? "table-wrap events-wrap is-empty" : "table-wrap events-wrap"}
      onScroll={onScroll}
    >
      <Table className="session-table events-table">
        <TableHeader>
          <TableRow>
            {HEADER_COLUMNS.map((column) => (
              <TableHead
                key={column.className}
                className={column.align === "right" ? `${column.className} text-right` : column.className}
              >
                {column.label}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((row) => {
            const expanded = row.id === expandedId;
            return (
              <Fragment key={row.id}>
                <TableRow
                  className={`events-row is-${row.level}${expanded ? " is-open" : ""}`}
                  aria-expanded={expanded}
                  onClick={() => onToggleRow(row.id)}
                >
                  <TableCell className="mono col-time">{formatClock(row.at)}</TableCell>
                  <TableCell className="col-family">
                    <Badge tone={row.family === "session" ? "info" : row.family === "listener" ? "success" : "neutral"}>{FAMILY_LABELS[row.family]}</Badge>
                  </TableCell>
                  <TableCell className="mono col-kind" title={row.kind}>
                    {row.kind}
                  </TableCell>
                  <TableCell className="col-summary" title={row.summary}>
                    {row.summary}
                  </TableCell>
                  <TableCell className="col-level text-right">
                    <span className={`events-level is-${row.level}`}>{row.level.toUpperCase()}</span>
                  </TableCell>
                </TableRow>
                {expanded ? (
                  <TableRow className="events-detail-row">
                    <TableCell colSpan={HEADER_COLUMNS.length}>
                      <pre className="mono">{row.detail}</pre>
                    </TableCell>
                  </TableRow>
                ) : null}
              </Fragment>
            );
          })}
        </TableBody>
      </Table>

      {/* 空态：暂停时提示缓冲仍在继续，否则提示等待新事件 */}
      <EmptyState
        table
        icon={<IconInbox className="i-20" />}
        title={paused ? "已暂停显示，事件仍在后台缓冲" : "暂无事件"}
        description={
          paused
            ? "点「继续刷新」把缓冲的事件一次性补进表格。"
            : "监听器增删、会话上下线与任务回执会实时出现在这里。"
        }
      />

      {!autoFollow ? (
        <button type="button" className="events-jump" onClick={onJumpLatest}>
          跳到最新
        </button>
      ) : null}
    </div>
  );
}
