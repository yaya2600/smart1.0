// 删除监听器确认弹窗：写操作不可撤销，必须先二次确认。
//
// 视觉复用 pic/index.html 的 #killModal 结构与 .kill-target/.kill-warning 样式，
// 卡片四角使用统一 .dialog 的 16px 圆角，窄屏下不溢出。
import { useEffect } from "react";
import { IconClose, IconWarning } from "./icons";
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
export function DeleteListenerDialog({
  listener,
  deleting,
  onClose,
  onConfirm,
}: DeleteListenerDialogProps) {
  // 当前状态胶囊：删除前明确告诉操作员是否会先停止运行中的监听器
  const status = listenerStatus(listener);

  // Esc 关闭；请求进行中不允许关闭，避免结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !deleting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [deleting, onClose]);

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !deleting) onClose();
      }}
    >
      <div
        className="dialog dialog-sm"
        role="dialog"
        aria-modal="true"
        aria-labelledby="deleteListenerTitle"
        aria-describedby="deleteListenerWarning"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="deleteListenerTitle">删除监听器？</h2>
              <p>将从 teamserver 永久移除该监听器配置，操作不可撤销。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭删除确认"
            onClick={onClose}
            disabled={deleting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="kill-target">
          <span className="cell-secondary">监听器</span>
          <span className="mono">{listener.name}</span>
          <span className={`listener-status ${status.className}`}>{status.label}</span>
        </div>
        <p className="kill-warning" id="deleteListenerWarning">
          若监听器正在运行，teamserver 会先停止监听端口，再删除配置。正在使用该监听器的
          payload 将无法继续回连。
        </p>

        <div className="dialog-foot">
          <button
            type="button"
            className="btn btn-ghost"
            onClick={onClose}
            disabled={deleting}
            autoFocus
          >
            取消
          </button>
          <button
            type="button"
            className="btn btn-danger"
            onClick={onConfirm}
            disabled={deleting}
          >
            {deleting ? "删除中…" : "确认删除"}
          </button>
        </div>
      </div>
    </div>
  );
}