// 删除确认弹窗：只从本机删除脚本，不触碰服务端。
//
// 弹窗保持受控：是否显示由父组件的 deleteTarget 决定，确认动作异步执行，
// 失败时父组件保留弹窗并把错误写进表单错误位。
//
// 交互约定：
// - 点遮罩关闭，点弹窗内部不关闭；
// - 取消按钮始终可用；确认按钮在 saving 时禁用，防止重复提交；
// - 弹窗不自行调用删除逻辑，只把确认事件交回页面壳，
//   这样写入失败的错误仍然落在编辑器底栏，不会出现两套错误展示。

import { IconTerminal } from "../../components/icons";
import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import type { ScriptRecord } from "../../lib/scriptLibrary";

/** 删除确认弹窗的输入。 */
export interface DeleteScriptDialogProps {
  /** 待删除脚本；null 表示弹窗关闭 */
  target: ScriptRecord | null;
  /** 写入中：禁用按钮，避免重复提交 */
  saving: boolean;
  /** 取消删除 */
  onCancel: () => void;
  /** 确认删除 */
  onConfirm: () => void;
}

/**
 * 删除确认弹窗。
 *
 * 文案刻意强调「只从本机删除」：脚本正文从不进入服务端，
 * 用户不需要担心删除动作影响已下发的命令或其它会话。
 */
export function DeleteScriptDialog({ target, saving, onCancel, onConfirm }: DeleteScriptDialogProps) {
  // 无目标时整块不渲染，调用方不需要再包一层条件
  if (!target) return null;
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
              <IconTerminal className="i-16" />
            </span>
            <div>
              <DialogTitle>删除脚本</DialogTitle>
              <DialogDescription>只从本机删除，不影响服务端与已下发的命令。</DialogDescription>
            </div>
          </div>
        </DialogHeader>
        {/* 目标信息：只显示名称，正文可能很长，不在这里预览 */}
        <div className="kill-target">
          <span className="cell-secondary">脚本</span>
          <span className="mono">{target.name}</span>
        </div>
        {/* 不可恢复提示：本机快照按时间保留，删除后没有回收站入口 */}
        <p className="kill-warning">删除后无法恢复；如需保留，请先复制正文另存。</p>
        <DialogFooter>
          <Button variant="ghost" type="button" onClick={onCancel}>
            取消
          </Button>
          {/* 确认：写入中禁用并改文案，和保存按钮保持同一套反馈 */}
          <Button variant="danger" type="button" disabled={saving} onClick={onConfirm}>
            {saving ? "删除中…" : "确认删除"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
