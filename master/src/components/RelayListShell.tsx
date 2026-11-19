// 中继列表外壳：标题、条数、「全部关闭」按钮与加载三态。
//
// 两张表（SOCKS5 / rportfwd）只有表格列不同，外壳完全一致，
// 因此抽成组件避免重复，也保证两个面板的交互口径不会漂移。
import type { ReactNode } from "react";
import { Button } from "./ui/button";
import { IconWarning } from "./icons";

/** 列表外壳入参。 */
export interface RelayListShellProps {
  /** 列表标题，例如「当前 SOCKS5 监听」 */
  title: string;
  /** 空态文案 */
  emptyText: string;
  /** 当前条数，会拼到标题后面 */
  count: number;
  /** 「全部关闭」是否正在执行 */
  clearing: boolean;
  /** 「全部关闭」是否禁用 */
  clearDisabled: boolean;
  /** 点击「全部关闭」 */
  onClear: () => void;
  /** 列表是否加载中 */
  loading: boolean;
  /** 列表加载错误；null 表示正常 */
  listError: string | null;
  /** 重新读取列表 */
  onRefresh: () => void;
  /** 正常态下的表格内容 */
  children: ReactNode;
}

/** 中继列表外壳。三态互斥：加载中 > 加载失败 > 空态 / 表格。 */
export function RelayListShell({
  title,
  emptyText,
  count,
  clearing,
  clearDisabled,
  onClear,
  loading,
  listError,
  onRefresh,
  children,
}: RelayListShellProps) {
  let body: ReactNode;
  if (loading) {
    body = <div className="relay-empty">正在读取中继列表…</div>;
  } else if (listError) {
    body = (
      <div className="relay-empty is-error" role="alert">
        <IconWarning className="i-16" />
        <span>{listError}</span>
        <Button variant="soft" type="button" onClick={onRefresh}>
          重新读取
        </Button>
      </div>
    );
  } else if (count === 0) {
    body = <div className="relay-empty">{emptyText}</div>;
  } else {
    body = children;
  }

  return (
    <div className="relay-list">
      <div className="relay-list-head">
        <span className="relay-list-title">
          {title} · {count} 条
        </span>
        <Button
          variant="danger-soft"
          className="relay-row-btn"
          type="button"
          disabled={clearDisabled}
          onClick={onClear}
        >
          {clearing ? "清理中…" : "全部关闭"}
        </Button>
      </div>
      {body}
    </div>
  );
}
