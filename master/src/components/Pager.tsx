// 分页条：凭证仓库与审计日志共用。
//
// 放在 .panel-foot 右侧，控件高度 26px 与 32px 面板脚垂直居中。
// 分页只改 offset，不直接发请求；数据 hook 监听 offset 变化后自动刷新。
//
// 控件用 shadcn/ui：每页条数是 Select，翻页是 Button(size=sm)。
// 视觉尺寸与旧 .pager-btn 一致，换成组件后不再需要单独维护这些样式。
import { Button } from "./ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./ui/select";
import { PAGE_SIZE_OPTIONS } from "../lib/pagerMath.ts";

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
export function Pager({ total, limit, offset, disabled = false, onOffsetChange, onLimitChange }: PagerProps) {
  // 至少保留 1 页，空结果时显示“第 1 / 1 页”。
  const pageCount = Math.max(1, Math.ceil(total / limit));
  const currentPage = Math.min(pageCount, Math.floor(offset / limit) + 1);
  // 边界判断：首页/上一页在第一页禁用，末页/下一页在最后一页禁用。
  const atFirst = currentPage <= 1;
  const atLast = currentPage >= pageCount;

  /** 每页条数切换：回到第一页，避免旧 offset 越界。 */
  const handleLimitChange = (value: string) => {
    onLimitChange(Number(value));
    onOffsetChange(0);
  };

  return (
    <div className="pager" role="group" aria-label="分页">
      <span className="pager-info">
        第 {currentPage} / {pageCount} 页 · 共 {total} 条
      </span>
      <div className="pager-size">
        <span>每页</span>
        <Select value={String(limit)} onValueChange={handleLimitChange} disabled={disabled}>
          <SelectTrigger className="h-[26px] w-[64px] text-[12px]" aria-label="每页条数">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {PAGE_SIZE_OPTIONS.map((size) => (
              <SelectItem key={size} value={String(size)}>
                {size}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      <div className="pager-buttons">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-[26px] px-2"
          disabled={disabled || atFirst}
          aria-label="第一页"
          onClick={() => onOffsetChange(0)}
        >
          «
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-[26px] px-2"
          disabled={disabled || atFirst}
          onClick={() => onOffsetChange(Math.max(0, offset - limit))}
        >
          上一页
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-[26px] px-2"
          disabled={disabled || atLast}
          onClick={() => onOffsetChange(offset + limit)}
        >
          下一页
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-[26px] px-2"
          disabled={disabled || atLast}
          aria-label="最后一页"
          onClick={() => onOffsetChange((pageCount - 1) * limit)}
        >
          »
        </Button>
      </div>
    </div>
  );
}
