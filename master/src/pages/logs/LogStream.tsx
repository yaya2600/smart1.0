// 运行日志的流视图：等宽滚动区、两种空态、「跳到最新」浮层。
//
// 只接收页面算好的行与回调，不持有轮询、字节偏移、过滤状态；
// Logs 页负责数据来源，本组件只负责一块可滚动的 <pre> 与空态文案。
// 滚动容器引用由页面持有，跟随到底与「跳到最新」都直接操作它。

import type { RefObject } from "react";
import { Button } from "../../components/ui/button";
import { IconInbox } from "../../components/icons";
import { parseLogLine, type LogRow } from "../../lib/logsApi";

import { EmptyState } from "../../components/ui/empty-state";
/** 组件的全部输入，均为 Logs 页的 state 或回调。 */
export interface LogStreamProps {
  /** 过滤后待渲染的行；级别已由页面预计算 */
  rows: LogRow[];
  /** 日志文件总数：0 表示 logs/ 里还没有文件，空态文案不同 */
  fileCount: number;
  /** 是否跟随底部；false 时显示「跳到最新」 */
  autoFollow: boolean;
  /** 滚动容器引用：页面用它做自动跟随与跳转 */
  streamRef: RefObject<HTMLPreElement>;
  /** 滚动回调：页面据此判断是否离开底部 */
  onScroll: () => void;
  /** 点击「跳到最新」：恢复跟随并滚到底 */
  onJumpLatest: () => void;
  /** 没有日志文件时重新扫描 logs/ 目录 */
  onReloadFiles: () => void;
  /** 筛选为空时一次性清空搜索词与级别页签 */
  onClearFilter: () => void;
}

export function LogStream({
  rows,
  fileCount,
  autoFollow,
  streamRef,
  onScroll,
  onJumpLatest,
  onReloadFiles,
  onClearFilter,
}: LogStreamProps) {
  return (
    <div className="logs-body">
      {rows.length === 0 ? (
        <EmptyState className="logs-empty">
          <span className="empty-icon">
            <IconInbox className="i-20" />
          </span>
          <h3>{fileCount === 0 ? "暂无日志文件" : "当前筛选没有可显示的行"}</h3>
          <p>
            {fileCount === 0
              ? "首次运行后日志会写到 exe 同级 logs/ 目录，落盘后自动出现在这里。"
              : "试试切换级别页签、清空搜索词，或等待新的日志输出。"}
          </p>
          <div className="actions">
            {fileCount === 0 ? (
              <Button variant="soft" onClick={onReloadFiles}>
                重新扫描
              </Button>
            ) : (
              <Button variant="soft" onClick={onClearFilter}>
                清除筛选
              </Button>
            )}
          </div>
        </EmptyState>
      ) : (
        <pre ref={streamRef} className="mono logs-stream" aria-label="日志内容" onScroll={onScroll}>
          {rows.map((row, index) => {
            const parts = parseLogLine(row.line);
            return (
              <span key={index} className={`log-line is-${row.level.toLowerCase()}`}>
                {parts.time ? <span className="log-ts">{parts.time}</span> : null}
                <span className="log-level">{row.level}</span>
                <span className="log-msg">{parts.message}</span>
                {"\n"}
              </span>
            );
          })}
        </pre>
      )}
      {!autoFollow ? (
        <button type="button" className="logs-jump" onClick={onJumpLatest}>
          跳到最新
        </button>
      ) : null}
    </div>
  );
}
