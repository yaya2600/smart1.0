// 删除抓取结果的确认弹窗：单条与批量共用一套结构。
//
// 与 scripts/DeleteScriptDialog 的差异：删除 loot 会连带清理产物目录里的
// 落盘文件，所以提示里必须写明「落盘文件也会一并清理」，避免用户以为只是
// 删掉列表索引。弹窗本身不调用任何命令，确认事件交回 Loot 页统一处理。
//
// 交互约定：
// - 点遮罩关闭，点弹窗内部不关闭；
// - 取消按钮始终可用；确认按钮在 saving 时禁用，防止重复提交；
// - 失败时父组件保留弹窗，错误以 Toast 呈现在页面右上角。

import { IconTrash } from "../../components/icons";
import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import type { LootItem } from "../../lib/lootApi";

/** 删除确认弹窗的输入。 */
export interface LootDeleteDialogProps {
  /** 单条删除的目标；批量删除时为 null */
  target: LootItem | null;
  /** 批量删除的条数；单条删除时为 0 */
  bulkCount: number;
  /** 删除进行中：禁用按钮，避免重复提交 */
  saving: boolean;
  /** 取消删除 */
  onCancel: () => void;
  /** 确认删除 */
  onConfirm: () => void;
}

/** 批量删除时的标题文案：条数来自当前选区。 */
function dialogTitle(target: LootItem | null, bulkCount: number): string {
  if (target !== null) return "删除抓取结果";
  return `删除 ${bulkCount} 条抓取结果`;
}

/**
 * 删除确认弹窗。
 *
 * 文案强调「落盘文件一并清理」：loot 正文可能已写入产物目录，
 * 只删索引会留下无主文件，用户需要知道这一点再决定是否继续。
 */
export function LootDeleteDialog({ target, bulkCount, saving, onCancel, onConfirm }: LootDeleteDialogProps) {
  // 既没有单条目标、也没有批量条数时整块不渲染
  if (target === null && bulkCount <= 0) return null;
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !saving) onCancel();
      }}
    >
      <DialogContent className="max-w-[408px]" showCloseButton={!saving} aria-busy={saving}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-danger-soft text-danger"
              aria-hidden="true"
            >
              <IconTrash className="i-16" />
            </span>
            <div>
              <DialogTitle>{dialogTitle(target, bulkCount)}</DialogTitle>
              <DialogDescription>库记录与产物目录里的落盘文件都会被删除。</DialogDescription>
            </div>
          </div>
        </DialogHeader>
        {/* 单条删除时展示目标，批量删除只报条数，避免撑爆弹窗 */}
        {target !== null ? (
          <div className="kill-target">
            <span className="cell-secondary">抓取结果</span>
            <span className="mono">
              #{target.id} · {target.name}
            </span>
          </div>
        ) : (
          <div className="kill-target">
            <span className="cell-secondary">已选条数</span>
            <span className="mono">{bulkCount}</span>
          </div>
        )}
        {/* 不可恢复提示：loot 没有回收站，删除后只能重新抓取 */}
        <p className="kill-warning">删除后无法恢复，落盘文件也会一并清理。</p>
        <DialogFooter>
          <Button variant="ghost" type="button" onClick={onCancel}>
            取消
          </Button>
          {/* 确认：进行中禁用并改文案，和按钮组保持同一套反馈 */}
          <Button variant="danger" type="button" disabled={saving} onClick={onConfirm}>
            {saving ? "删除中…" : "确认删除"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
