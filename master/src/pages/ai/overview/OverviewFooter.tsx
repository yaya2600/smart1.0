// 首页面板脚：汇总数 + 状态图例 + 分页条。
// 独立成文件后，表格与页脚各自只关心自己的入参，避免主组件继续膨胀。
import { Pager } from "../../../components/Pager";
import { footText } from "./helpers";

/** 页脚组件入参。 */
export interface OverviewFooterProps {
  /** 是否处于空态（空态时用空态摘要替换汇总数） */
  isEmpty: boolean;
  /** 空态摘要文案 */
  emptyFoot: string;
  /** 当前可见行数（Agent 会话 + 远程目标），用于左侧汇总文案 */
  visibleCount: number;
  /** 表格总行数（会话总数 + 远程目标总数），用于左侧汇总文案 */
  totalCount: number;
  /** 参与分页的 Agent 会话数（远程目标固定排在末页之后，不参与分页） */
  agentCount: number;
  /** 分页状态与操作 */
  pager: {
    /** 每页条数 */
    limit: number;
    /** 当前跳过条数 */
    offset: number;
    /** 修改 offset */
    setOffset: (next: number) => void;
    /** 修改每页条数 */
    setLimit: (next: number) => void;
  };
  /** 加载中时禁用翻页 */
  loading: boolean;
}

/** 渲染面板脚。 */
// 页脚不持有任何状态：分页状态全部由父级传入。
export function OverviewFooter({
  isEmpty,
  emptyFoot,
  visibleCount,
  totalCount,
  agentCount,
  pager,
  loading,
}: OverviewFooterProps) {
  // 空态与有数据共用同一套页脚结构，只替换左侧汇总文案。
  // 分页条只在存在 Agent 会话时渲染：远程目标不分页，0 个 Agent 时整条隐藏。
  return (
    // 空态时汇总数换成空态摘要，避免显示「显示 0 个 · 共 0 个」这种废话。
    <footer className="panel-foot">
      <span>{isEmpty ? emptyFoot : footText(visibleCount, totalCount)}</span>
      <div className="foot-meta">
        {/* 图例固定两颗：颜色含义与表格行状态一一对应，不随筛选变化。 */}
        <span className="legend-item is-active">
          <i className="legend-dot" aria-hidden="true" />
          活跃
        </span>
        <span className="legend-item is-sleep">
          <i className="legend-dot is-sleep" aria-hidden="true" />
          休眠
        </span>
        {/* 没有 Agent 会话时整条分页器连同分隔线一起隐藏：
            远程目标不参与分页，再显示「第 1 / 1 页 · 共 0 条」只会和左侧汇总数打架。 */}
        {agentCount > 0 ? (
          <>
            <span className="foot-sep" aria-hidden="true" />
            <Pager
              total={agentCount}
              limit={pager.limit}
              offset={pager.offset}
              disabled={loading}
              onOffsetChange={pager.setOffset}
              onLimitChange={pager.setLimit}
            />
          </>
        ) : null}
      </div>
    </footer>
  );
}
