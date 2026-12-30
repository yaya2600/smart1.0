// 首页面板脚：极简汇总 + 按需分页。
// 取消冗余的静态「活跃 / 休眠」图例；仅当 Agent 超过一页时才渲染分页控件，
// 避免与下方全局状态栏叠成厚重的双底栏。
import { Pager } from "../../components/Pager";
import { footText } from "./helpers";

/** 页脚组件入参。 */
export interface OverviewFooterProps {
  /** 是否处于空态 */
  isEmpty: boolean;
  /** 空态摘要文案 */
  emptyFoot: string;
  /** 当前可见行数（Agent 会话 + 远程目标） */
  visibleCount: number;
  /** 表格总行数 */
  totalCount: number;
  /** 参与分页的 Agent 会话数 */
  agentCount: number;
  /** 分页状态与操作 */
  pager: {
    limit: number;
    offset: number;
    setOffset: (next: number) => void;
    setLimit: (next: number) => void;
  };
  /** 加载中时禁用翻页 */
  loading: boolean;
}

/** 渲染面板脚：无多页数据时完全收起，减少底部“双底栏”厚重感。 */
export function OverviewFooter({
  isEmpty,
  emptyFoot,
  visibleCount,
  totalCount,
  agentCount,
  pager,
  loading,
}: OverviewFooterProps) {
  const hasMultiplePages = agentCount > pager.limit;
  // 只有单页且非空态时不需要额外一条 32px 底栏（在线总数已在全局状态栏呈现）。
  if (!isEmpty && !hasMultiplePages) return null;

  return (
    <footer className="panel-foot">
      <span>{isEmpty ? emptyFoot : footText(visibleCount, totalCount)}</span>
      {hasMultiplePages ? (
        <div className="foot-meta">
          <Pager
            total={agentCount}
            limit={pager.limit}
            offset={pager.offset}
            disabled={loading}
            onOffsetChange={pager.setOffset}
            onLimitChange={pager.setLimit}
          />
        </div>
      ) : null}
    </footer>
  );
}
