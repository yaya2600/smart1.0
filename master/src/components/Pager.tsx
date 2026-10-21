// 分页条：凭证仓库与审计日志共用。
//
// 放在 .panel-foot 右侧，保持与首页相同的 36px 面板脚高度。
// 分页只改 offset，不直接发请求；数据 hook 监听 offset 变化后自动刷新。
import type { ChangeEvent } from "react";

/** 可选每页条数；20 适合凭证，50/100 适合审计日志快速翻页。 */
const PAGE_SIZE_OPTIONS = [20, 50, 100];

/** 组件入参。 */
export interface PagerProps {
  /** 符合筛选条件的总条数 */
  total: number;
  /** 每页条数 */
  limit: number;
  /** 当前跳过的条数 */
  offset: number;
  /** 请求进行中时禁用翻页，避免连点发出多组请求 */
  disabled?: boolean;
  /** 修改 offset */
  onOffsetChange: (offset: number) => void;
  /** 修改每页条数 */
  onLimitChange: (limit: number) => void;
}

/** 分页条。 */
export function Pager({
  total,
  limit,
  offset,
  disabled = false,
  onOffsetChange,
  onLimitChange,
}: PagerProps) {
  // 至少保留 1 页，空结果时显示“第 1 / 1 页”。
  const pageCount = Math.max(1, Math.ceil(total / limit));
  const currentPage = Math.min(pageCount, Math.floor(offset / limit) + 1);
  // 边界判断：首页/上一页在第一页禁用，末页/下一页在最后一页禁用。
  const atFirst = currentPage <= 1;
  const atLast = currentPage >= pageCount;

  /** 每页条数切换：回到第一页，避免旧 offset 越界。 */
  const handleLimitChange = (event: ChangeEvent<HTMLSelectElement>) => {
    onLimitChange(Number(event.target.value));
    onOffsetChange(0);
  };

  return (
    <div className="pager" role="group" aria-label="分页">
      <span className="pager-info">
        第 {currentPage} / {pageCount} 页 · 共 {total} 条
      </span>
      <label className="pager-size">
        每页
        <select
          value={limit}
          onChange={handleLimitChange}
          disabled={disabled}
          aria-label="每页条数"
        >
          {PAGE_SIZE_OPTIONS.map((size) => (
            <option key={size} value={size}>
              {size}
            </option>
          ))}
        </select>
      </label>
      <div className="pager-buttons">
        <button
          type="button"
          className="pager-btn"
          disabled={disabled || atFirst}
          aria-label="第一页"
          onClick={() => onOffsetChange(0)}
        >
          «
        </button>
        <button
          type="button"
          className="pager-btn"
          disabled={disabled || atFirst}
          onClick={() => onOffsetChange(Math.max(0, offset - limit))}
        >
          上一页
        </button>
        <button
          type="button"
          className="pager-btn"
          disabled={disabled || atLast}
          onClick={() => onOffsetChange(offset + limit)}
        >
          下一页
        </button>
        <button
          type="button"
          className="pager-btn"
          disabled={disabled || atLast}
          aria-label="最后一页"
          onClick={() => onOffsetChange((pageCount - 1) * limit)}
        >
          »
        </button>
      </div>
    </div>
  );
}