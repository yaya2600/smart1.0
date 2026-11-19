// 首页面板脚：汇总数 + 状态图例 + 最后同步时间 + 分页条。
// 独立成文件后，表格与页脚各自只关心自己的入参，避免主组件继续膨胀。
import { Pager } from "../../../components/Pager";
import { footText } from "./helpers";

/** 页脚组件入参。 */
export interface OverviewFooterProps {
  /** 是否处于空态（空态时用空态摘要替换汇总数） */
  isEmpty: boolean;
  /** 空态摘要文案 */
  emptyFoot: string;
  /** 当前筛选后的可见会话数 */
  visibleCount: number;
  /** 会话总数 */
  totalCount: number;
  /** 最后同步文案（加载中 / 失败 / 相对时间） */
  syncText: string;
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
// 页脚不持有任何状态：分页与同步文案都由父级传入，
// 这样表格刷新时页脚只跟着重渲染，不会产生额外请求。
export function OverviewFooter({
  isEmpty,
  emptyFoot,
  visibleCount,
  totalCount,
  syncText,
  pager,
  loading,
}: OverviewFooterProps) {
  // 空态与有数据共用同一套页脚结构，只替换左侧汇总文案。
  // 分页条始终渲染：页码位置固定后，加载完成时不会出现高度跳动。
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
        <span className="foot-sep" aria-hidden="true" />
        <span>{syncText}</span>
        <Pager
          total={visibleCount}
          limit={pager.limit}
          offset={pager.offset}
          disabled={loading}
          onOffsetChange={pager.setOffset}
          onLimitChange={pager.setLimit}
        />
      </div>
    </footer>
  );
}
