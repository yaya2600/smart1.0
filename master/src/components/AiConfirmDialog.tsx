// 危险动作确认弹窗：AI 命中删除、关机、终止进程等模式时，由操作员在这里点一次确认。
//
// 安全边界：
// 1. 没有任何自动批准路径，也不会轮询后自动确认；
// 2. 确认令牌只在内存里传递，不显示、不写日志、不落 localStorage；
// 3. 令牌过期或用户关闭弹窗后，服务端等待上限到达即按取消处理。
import { useEffect, useState } from "react";
import { confirmAiRun, formatCountdown, riskLabel } from "../lib/aiRun";
import type { PendingView, RunSnapshot } from "../lib/aiRunTypes";
import { httpStatusMessage, parseHttpError } from "../lib/apiError";
import { IconClose, IconWarning } from "./icons";

/** 弹窗入参。 */
export interface AiConfirmDialogProps {
  /** 当前 run ID。 */
  runId: string;
  /** 服务端返回的待确认动作。 */
  pending: PendingView;
  /** 关闭弹窗；不会批准动作。 */
  onClose: () => void;
  /** 确认成功后回灌服务端快照；父组件据此继续轮询。 */
  onConfirmed: (snapshot: RunSnapshot) => void;
}

/** 把任意异常还原成可读中文。 */
function describeError(caught: unknown): string {
  const detail = parseHttpError(caught);
  const statusHint = httpStatusMessage(detail.status);
  if (statusHint) return `${statusHint}（${detail.message}）`;
  if (detail.code) return `${detail.code}：${detail.message}`;
  return detail.message || "确认失败，请重试";
}

/** 危险动作确认弹窗。 */
export function AiConfirmDialog({ runId, pending, onClose, onConfirmed }: AiConfirmDialogProps) {
  // 提交中：禁止重复点击与 Esc 关闭，避免请求结果丢失。
  const [submitting, setSubmitting] = useState(false);
  // 确认失败原因。
  const [error, setError] = useState<string | null>(null);
  // 当前 Unix 秒，用于实时刷新倒计时。
  const [nowSecs, setNowSecs] = useState(() => Math.floor(Date.now() / 1000));

  // 每秒推进倒计时；过期后确认按钮立即禁用。
  useEffect(() => {
    const timer = window.setInterval(() => {
      setNowSecs(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, []);

  // Esc 关闭：只在没有提交请求时允许。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, submitting]);

  const expired = nowSecs >= pending.expires_at_secs;
  const canConfirm = !expired && !submitting;

  /** 提交一次性令牌；成功后由父组件用快照接管状态。 */
  const handleConfirm = async () => {
    if (!canConfirm) return;
    setSubmitting(true);
    setError(null);
    try {
      const snapshot = await confirmAiRun(runId, pending.token);
      onConfirmed(snapshot);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="overlay modal-overlay is-open" role="presentation">
      <div
        className="dialog approval-dialog ai-confirm-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="aiConfirmTitle"
        aria-describedby="aiConfirmDesc"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-18" />
            </span>
            <div>
              <h2 id="aiConfirmTitle">危险操作待确认</h2>
              <p id="aiConfirmDesc">AI 已暂停执行。只有在这里手动确认后，动作才会继续。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭确认弹窗"
            title="关闭（不会批准动作）"
            onClick={onClose}
            disabled={submitting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="approval-meta">
          <div>
            <span>工具</span>
            <strong className="mono">{pending.tool || "未知工具"}</strong>
          </div>
          <div>
            <span>风险</span>
            <strong className="approval-risk-danger">{riskLabel(pending.risk)}</strong>
          </div>
          <div>
            <span>剩余有效期</span>
            <strong className={expired ? "approval-risk-danger" : ""}>
              {formatCountdown(pending.expires_at_secs, nowSecs)}
            </strong>
          </div>
        </div>

        <div className="approval-summary">
          <span className="approval-block-title">操作摘要</span>
          <p>{pending.summary || "服务端未提供摘要，请谨慎确认。"}</p>
        </div>

        {expired ? (
          <p className="approval-error" role="alert">
            确认令牌已过期，本次动作不会执行。关闭弹窗后重新下达指令。
          </p>
        ) : null}

        {error ? (
          <p className="approval-error" role="alert">
            {error}
          </p>
        ) : null}

        <div className="dialog-foot">
          <button type="button" className="btn btn-soft" onClick={onClose} disabled={submitting} autoFocus>
            取消
          </button>
          <button
            type="button"
            className="btn btn-danger"
            onClick={() => void handleConfirm()}
            disabled={!canConfirm}
          >
            {submitting ? "确认中…" : "确认执行"}
          </button>
        </div>
      </div>
    </div>
  );
}
