// 删除操作员确认弹窗：写操作不可撤销，必须先二次确认。
//
// 视觉复用 pic/index.html 的 #killModal 结构与 .kill-target/.kill-warning 样式，
// 卡片四角使用统一 .dialog 的 16px 圆角，窄屏下不溢出。
import { useEffect } from "react";
import { IconClose, IconWarning } from "./icons";
import { presenceClass, presenceLabel, roleClass, roleLabel } from "../lib/operatorFormat";
import type { ApiOperatorSummary } from "../lib/operatorTypes";

/** 删除确认弹窗入参。 */
export interface DeleteOperatorDialogProps {
  /** 待删除的真实操作员摘要 */
  operator: ApiOperatorSummary;
  /** 父级删除请求是否进行中；true 时禁用关闭与确认 */
  deleting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 确认删除 */
  onConfirm: () => void;
}

/** 删除操作员确认弹窗。 */
export function DeleteOperatorDialog({
  operator,
  deleting,
  onClose,
  onConfirm,
}: DeleteOperatorDialogProps) {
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
        aria-labelledby="deleteOperatorTitle"
        aria-describedby="deleteOperatorWarning"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="deleteOperatorTitle">删除操作员？</h2>
              <p>将从 teamserver 永久移除该账号，操作不可撤销。</p>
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
          <span className="cell-secondary">操作员</span>
          <span className="mono">{operator.username}</span>
          <span className={`role-pill ${roleClass(operator.role)}`}>
            {roleLabel(operator.role)}
          </span>
          <span className={`presence-pill ${presenceClass(operator.online)}`}>
            {presenceLabel(operator.online)}
          </span>
        </div>
        <p className="kill-warning" id="deleteOperatorWarning">
          删除后该账号立即失效，teamserver 会同时撤销它的全部在线会话。正在使用该账号的
          WebSocket 连接会立即断开。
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
