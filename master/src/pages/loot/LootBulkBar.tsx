// 抓取结果批量操作工具条：选中至少一行后出现在面板头与表格之间。
//
// 结构与 components/BatchSessionBar 共用 .batch-bar 一套 CSS，但按钮语义不同
// （会话条是「结束会话 / 卸载」，这里是「另存 / 删除」），因此单独成件，
// 避免为了复用把会话专有文案写进通用组件。
import { IconClose, IconDownload, IconTrash } from "../../components/icons";
import { Button } from "../../components/ui/button";

/** 工具条入参。 */
export interface LootBulkBarProps {
  /** 已选条数 */
  count: number;
  /** 批量另存或批量删除进行中：禁用全部按钮 */
  busy: boolean;
  /** 把当前选区另存到系统下载目录 */
  onSaveAll: () => void;
  /** 打开批量删除确认弹窗 */
  onDeleteAll: () => void;
  /** 清空选区 */
  onClear: () => void;
}

/** 抓取结果批量操作工具条。 */
export function LootBulkBar({ count, busy, onSaveAll, onDeleteAll, onClear }: LootBulkBarProps) {
  return (
    <div className="batch-bar" role="region" aria-label="抓取结果批量操作">
      <div className="batch-info">
        <span className="batch-count">已选 {count} 项</span>
        <span className="batch-hint">Ctrl 单击多选，Shift 单击连选；也可勾选行首复选框</span>
      </div>
      <div className="batch-actions">
        <Button variant="ghost" type="button" onClick={onClear} disabled={busy}>
          <IconClose className="i-12" />
          清除选择
        </Button>
        <Button variant="soft" type="button" onClick={onSaveAll} disabled={busy}>
          <IconDownload className="i-12" />
          {busy ? "处理中…" : "批量另存"}
        </Button>
        <Button variant="danger-soft" type="button" onClick={onDeleteAll} disabled={busy}>
          <IconTrash className="i-12" />
          批量删除…
        </Button>
      </div>
    </div>
  );
}
