// 删除载荷确认弹窗：删除本机 Core 的构建记录与产物，必须先二次确认。
//
// 视觉复用 pic/index.html 的 #killModal 结构与 .kill-target/.kill-warning 样式，
// 与「删除监听器」保持同一套卡片、圆角和危险按钮规范。
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { IconTrash } from "./icons";
import { formatBytes } from "../lib/payloadFormat";
import type { ApiPayloadSummary } from "../lib/payloadTypes";

/** 删除确认弹窗入参。 */
export interface DeletePayloadDialogProps {
  /** 待删除的真实载荷摘要 */
  payload: ApiPayloadSummary;
  /** 父级删除请求是否进行中；true 时禁用关闭与确认 */
  deleting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 确认删除 */
  onConfirm: () => void;
}

/** 删除载荷确认弹窗。 */
export function DeletePayloadDialog({ payload, deleting, onClose, onConfirm }: DeletePayloadDialogProps) {
  // ID 只展示前 8 位，和列表行保持一致；完整 ID 悬停可看
  const shortId = payload.id.slice(0, 8);

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !deleting) onClose();
      }}
    >
      <DialogContent className="max-w-[408px]" showCloseButton={!deleting}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-danger-soft text-danger"
              aria-hidden="true"
            >
              <IconTrash className="i-16" />
            </span>
            <div>
              <DialogTitle>删除载荷？</DialogTitle>
              <DialogDescription>将从本机 Core 永久移除该构建记录与产物，操作不可撤销。</DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className="kill-target kill-target-payload">
          <span className="cell-secondary">载荷</span>
          <span className="mono" title={payload.name}>
            {payload.name || "未命名载荷"}
          </span>
          <span className="cell-secondary mono" title={payload.id}>
            #{shortId}
          </span>
          <span className="cell-secondary">{formatBytes(payload.size_bytes)}</span>
        </div>
        <p className="kill-warning" id="deletePayloadWarning">
          仅删除本机 Core 里的构建记录与产物，不影响已投放的 agent；已下载到本地的文件不受影响。
        </p>

        <DialogFooter>
          <Button variant="ghost" type="button" onClick={onClose} disabled={deleting} autoFocus>
            取消
          </Button>
          <Button variant="danger" type="button" onClick={onConfirm} disabled={deleting}>
            {deleting ? "删除中…" : "确认删除"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
