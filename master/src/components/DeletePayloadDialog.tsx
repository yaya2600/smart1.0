// 删除载荷确认弹窗：删除 teamserver 构建记录与产物，必须先二次确认。
//
// 视觉复用 pic/index.html 的 #killModal 结构与 .kill-target/.kill-warning 样式，
// 与「删除监听器」保持同一套卡片、圆角和危险按钮规范。
import { useEffect } from "react";
import { IconClose, IconTrash } from "./icons";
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
export function DeletePayloadDialog({
  payload,
  deleting,
  onClose,
  onConfirm,
}: DeletePayloadDialogProps) {
  // ID 只展示前 8 位，和列表行保持一致；完整 ID 悬停可看
  const shortId = payload.id.slice(0, 8);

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
        aria-labelledby="deletePayloadTitle"
        aria-describedby="deletePayloadWarning"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconTrash className="i-16" />
            </span>
            <div>
              <h2 id="deletePayloadTitle">删除载荷？</h2>
              <p>将从 teamserver 永久移除该构建记录与产物，操作不可撤销。</p>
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
          仅删除 teamserver 上的构建记录与产物，不影响已投放的 agent；已下载到本地的文件不受影响。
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
