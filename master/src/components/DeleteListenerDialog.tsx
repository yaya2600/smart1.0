// 删除监听器确认弹窗：写操作不可撤销，必须先二次确认。
//
// 视觉复用 pic/index.html 的 #killModal 结构与 .kill-target/.kill-warning 样式，
// 卡片四角使用统一 .dialog 的 16px 圆角，窄屏下不溢出。
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { IconWarning } from "./icons";
import { listenerStatus } from "../lib/listenerFormat";
import type { ApiListenerSummary } from "../lib/listenerTypes";

/** 删除确认弹窗入参。 */
export interface DeleteListenerDialogProps {
  /** 待删除的真实监听器摘要 */
  listener: ApiListenerSummary;
  /** 父级删除请求是否进行中；true 时禁用关闭与确认 */
  deleting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 确认删除 */
  onConfirm: () => void;
}

/** 删除监听器确认弹窗。 */
export function DeleteListenerDialog({ listener, deleting, onClose, onConfirm }: DeleteListenerDialogProps) {
  // 当前状态胶囊：删除前明确告诉操作员是否会先停止运行中的监听器
  const status = listenerStatus(listener);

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
              <IconWarning className="i-16" />
            </span>
            <div>
              <DialogTitle>删除监听器？</DialogTitle>
              <DialogDescription>将从 SmartLink 永久移除该监听器配置，操作不可撤销。</DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className="kill-target">
          <span className="cell-secondary">监听器</span>
          <span className="mono">{listener.name}</span>
          <span className={`ui-badge listener-status ${status.className}`}>{status.label}</span>
        </div>
        <p className="kill-warning" id="deleteListenerWarning">
          若监听器正在运行，SmartLink 会先停止监听端口，再删除配置。正在使用该监听器的 payload
          将无法继续回连。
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
