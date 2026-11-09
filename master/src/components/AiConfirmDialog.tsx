// 危险动作确认弹窗：AI 命中删除、关机、终止进程等模式时，由操作员在这里点一次确认。
//
// 一次模型回复里可能产生多个危险动作（例如批量注销 12 个 agent）。服务端会把
// 它们合并成一个批次、签发一个覆盖全批次的令牌，所以这里只弹一次、只点一次。
//
// 安全边界：
// 1. 没有任何自动批准路径，也不会轮询后自动确认；
// 2. 确认令牌只在内存里传递，不显示、不写日志、不落 localStorage；
// 3. 界面只提供「确认一次」与「拒绝执行」，不提供批量放行开关：
//    每一次危险批次都必须由操作员本人过目；
// 4. 令牌过期或用户关闭弹窗后，服务端等待上限到达即按取消处理；
// 5. 危险模式只做关键词提醒，可能漏判，不是安全边界。
import { useEffect, useState } from "react";
import { confirmAiRun, denyAiRun, formatCountdown, riskLabel } from "../lib/aiRun";
import type { PendingView, RunSnapshot } from "../lib/aiRunTypes";
import { httpStatusMessage, parseHttpError } from "../lib/apiError";
import { IconClose, IconWarning } from "./icons";

/** 令牌过期后自动关闭弹窗的延迟（毫秒）：留 3 秒给操作员看清「已过期」。 */
const EXPIRED_AUTO_CLOSE_MS = 3000;

/** 弹窗入参。 */
export interface AiConfirmDialogProps {
  /** 当前 run ID。 */
  runId: string;
  /** 服务端返回的待确认批次。 */
  pending: PendingView;
  /** 关闭弹窗；不会批准动作。 */
  onClose: () => void;
  /** 确认或拒绝成功后回灌服务端快照；父组件据此继续轮询。 */
  onResolved: (snapshot: RunSnapshot) => void;
}

/** 把任意异常还原成可读中文。 */
function describeError(caught: unknown): string {
  const detail = parseHttpError(caught);
  const statusHint = httpStatusMessage(detail.status);
  if (statusHint) return `${statusHint}（${detail.message}）`;
  if (detail.code) return `${detail.code}：${detail.message}`;
  return detail.message || "确认失败，请重试";
}

/** 把参数对象格式化成可读 JSON；无法序列化时退回字符串。 */
function formatArgs(args: unknown): string {
  try {
    return JSON.stringify(args, null, 2) ?? String(args);
  } catch {
    return String(args);
  }
}

/** 危险动作确认弹窗。 */
export function AiConfirmDialog({ runId, pending, onClose, onResolved }: AiConfirmDialogProps) {
  // 确认请求在途：禁止重复点击与 Esc 关闭，避免请求结果丢失。
  const [submitting, setSubmitting] = useState(false);
  // 拒绝请求在途：与确认互斥，两个按钮同时禁用。
  const [denying, setDenying] = useState(false);
  // 确认/拒绝失败原因。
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

  const expired = nowSecs >= pending.expires_at_secs;
  // 任一请求在途都视为忙：两个动作互斥，避免并发改动同一个 run 的状态。
  const busy = submitting || denying;

  // Esc 关闭：只在没有请求在途时允许。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, busy]);

  // 令牌过期后自动收尾：弹窗停留没有意义，3 秒后自行关闭，让操作员重新下达指令。
  useEffect(() => {
    if (!expired) return;
    const timer = window.setTimeout(() => {
      onClose();
    }, EXPIRED_AUTO_CLOSE_MS);
    return () => window.clearTimeout(timer);
  }, [expired, onClose]);

  const canConfirm = !expired && !busy;
  // 过期后拒绝也没有意义：服务端已按取消处理，只保留关闭。
  const canDeny = !expired && !busy;
  const count = Math.max(pending.count || 0, pending.items.length, 1);
  const batched = count > 1;

  /** 提交确认令牌；成功后由父组件用快照接管状态。 */
  const handleConfirm = async () => {
    if (!canConfirm) return;
    setSubmitting(true);
    setError(null);
    try {
      // 只批准当前批次：界面不再提供 run 级放行开关。
      const snapshot = await confirmAiRun(runId, pending.token, "once");
      onResolved(snapshot);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setSubmitting(false);
    }
  };

  /** 拒绝整批动作；服务端把 run 收尾为 `confirm_denied`，什么都不会执行。 */
  const handleDeny = async () => {
    if (!canDeny) return;
    setDenying(true);
    setError(null);
    try {
      const snapshot = await denyAiRun(runId);
      onResolved(snapshot);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setDenying(false);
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
              <h2 id="aiConfirmTitle">
                {batched ? `危险操作待确认（${count} 项）` : "危险操作待确认"}
              </h2>
              <p id="aiConfirmDesc">
                AI 已暂停执行。核对下面的动作后点一次确认，整批一起执行。
              </p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭确认弹窗"
            title="关闭（不会批准动作）"
            onClick={onClose}
            disabled={busy}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <p className="approval-hint" role="note">
          关键词提醒可能漏掉等价写法；它不是安全边界，请核对完整命令与目标（参数已脱敏，超长内容截断显示）。
        </p>

        <div className="approval-meta">
          <div>
            <span>工具</span>
            <strong className="mono">
              {pending.tool === "batch" ? "批量操作" : pending.tool || "未知工具"}
            </strong>
          </div>
          <div>
            <span>风险</span>
            <strong className="approval-risk-danger">{riskLabel(pending.risk)}</strong>
          </div>
          <div>
            <span>操作条数</span>
            <strong>{count} 项</strong>
          </div>
          <div>
            <span>剩余有效期</span>
            <strong className={expired ? "approval-risk-danger" : ""}>
              {formatCountdown(pending.expires_at_secs, nowSecs)}
            </strong>
          </div>
          <div>
            <span>申请人</span>
            <strong className="mono">{pending.operator || "未知"}</strong>
          </div>
        </div>

        <div className="approval-summary">
          <span className="approval-block-title">操作摘要</span>
          <p>{pending.summary || "服务端未提供摘要，请谨慎确认。"}</p>
        </div>

        {pending.items.length > 0 ? (
          <div className="ai-confirm-list" aria-label="待确认动作明细">
            {pending.items.map((item, index) => (
              <div className="ai-confirm-item" key={`${item.tool}-${index}`}>
                <div className="ai-confirm-item-head">
                  <span className="ai-confirm-index">{index + 1}</span>
                  <span className="ai-confirm-tool mono">{item.tool || "工具"}</span>
                  {item.target ? (
                    <span className="ai-confirm-target">目标：{item.target}</span>
                  ) : null}
                </div>
                <p className="ai-confirm-text">{item.summary}</p>
                {item.args === undefined || item.args === null ? null : (
                  <pre className="ai-confirm-args">{formatArgs(item.args)}</pre>
                )}
              </div>
            ))}
          </div>
        ) : null}

        {expired ? (
          <p className="approval-error" role="alert">
            确认令牌已过期，本次动作不会执行。弹窗即将关闭，请重新下达指令。
          </p>
        ) : null}

        {error ? (
          <p className="approval-error" role="alert">
            {error}
          </p>
        ) : null}

        <div className="dialog-foot">
          <button type="button" className="btn btn-soft" onClick={onClose} disabled={busy} autoFocus>
            取消
          </button>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void handleDeny()}
            disabled={!canDeny}
          >
            {denying ? "拒绝中…" : "拒绝执行"}
          </button>
          <button
            type="button"
            className="btn btn-danger"
            onClick={() => void handleConfirm()}
            disabled={!canConfirm}
          >
            {submitting ? "确认中…" : batched ? `全部执行（${count} 项）` : "确认执行"}
          </button>
        </div>
      </div>
    </div>
  );
}
