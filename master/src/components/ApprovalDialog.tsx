// AI 审批决策弹窗：展示写工具参数，由人批准或拒绝。
//
// 安全边界：本组件没有任何自动批准路径；高危记录必须手动输入完整 target，
// 且批准成功后的一次性 token 只显示在当前弹窗里，关闭即丢失。
import { useEffect, useState } from "react";
import { approveApproval, approvalErrorInfo, denyApproval, requiresExactTarget } from "../lib/aiApprovals";
import type { ApiApproval, ApprovalDecisionResult, ApprovalErrorInfo } from "../lib/aiApprovalTypes";
import { IconCheck, IconClose, IconShield, IconWarning } from "./icons";

/** 批准后的默认有效期（秒），与 `ai-core` 的 DEFAULT_TTL_SECS 一致。 */
const DEFAULT_APPROVAL_TTL_SECS = 120;

/** 批准后的有效期上限（秒），与 `ai-core` 的 MAX_TTL_SECS 一致。 */
const MAX_APPROVAL_TTL_SECS = 600;

/** 弹窗入参。 */
export interface ApprovalDialogProps {
  /** 待查看/决策的审批记录。 */
  approval: ApiApproval;
  /** 关闭弹窗。 */
  onClose: () => void;
  /** 决策成功回调；父级据此刷新列表。 */
  onDecided: (result: ApprovalDecisionResult) => void;
}

/** 把 Unix 秒格式化为本机时间。 */
function formatUnix(unix: number): string {
  return new Date(unix * 1000).toLocaleString("zh-CN", { hour12: false });
}

/** 审批决策弹窗。 */
export function ApprovalDialog({ approval, onClose, onDecided }: ApprovalDialogProps) {
  // 当前提交方向；null 表示空闲
  const [pending, setPending] = useState<"approve" | "deny" | null>(null);
  // 决策成功结果；存在后弹窗切换为结果视图
  const [result, setResult] = useState<ApprovalDecisionResult | null>(null);
  // 错误信封
  const [error, setError] = useState<ApprovalErrorInfo | null>(null);
  // 高危确认输入
  const [confirm, setConfirm] = useState("");
  // 批准有效期（秒），字符串便于受控输入
  const [ttlText, setTtlText] = useState(String(DEFAULT_APPROVAL_TTL_SECS));
  // 批准备注 / 拒绝原因
  const [reason, setReason] = useState("");
  // token 复制状态
  const [copied, setCopied] = useState(false);
  // 当前秒级时间，用于实时显示剩余有效期
  const [nowUnix, setNowUnix] = useState(() => Math.floor(Date.now() / 1000));

  // 每秒推进剩余时间，过期后立即禁用决策按钮
  useEffect(() => {
    if (result !== null) return;
    const timer = window.setInterval(() => {
      setNowUnix(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [result]);

  // Esc 关闭；提交中禁止关闭，避免请求结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && pending === null) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, pending]);

  const remaining = approval.expires_unix - nowUnix;
  const decidable = approval.status === "pending" && remaining > 0;
  const danger = requiresExactTarget(approval.risk);
  const targetMatches = !danger || confirm.trim() === (approval.target ?? "");
  const ttl = Number(ttlText);
  const ttlValid = Number.isInteger(ttl) && ttl >= 1 && ttl <= MAX_APPROVAL_TTL_SECS;
  const canApprove = decidable && targetMatches && ttlValid && pending === null;
  const canDeny = decidable && reason.trim().length > 0 && pending === null;

  /** 提交批准；token 只在成功响应里出现一次。 */
  const handleApprove = async () => {
    if (!canApprove) return;
    setPending("approve");
    setError(null);
    try {
      const decision = await approveApproval({
        approvalId: approval.approval_id,
        confirm: danger ? confirm.trim() : undefined,
        ttlSecs: ttl,
        reason: reason.trim() || undefined,
      });
      setResult(decision);
      onDecided(decision);
    } catch (caught) {
      setError(approvalErrorInfo(caught));
    } finally {
      setPending(null);
    }
  };

  /** 提交拒绝；原因由审批库再次强制校验。 */
  const handleDeny = async () => {
    if (!canDeny) return;
    setPending("deny");
    setError(null);
    try {
      const decision = await denyApproval({
        approvalId: approval.approval_id,
        reason: reason.trim(),
      });
      setResult(decision);
      onDecided(decision);
    } catch (caught) {
      setError(approvalErrorInfo(caught));
    } finally {
      setPending(null);
    }
  };

  /** 复制一次性 token。 */
  const copyToken = async () => {
    const token = result?.consent_token;
    if (!token) return;
    try {
      await navigator.clipboard.writeText(token);
      setCopied(true);
    } catch {
      setCopied(false);
      setError({ code: "COPY_FAILED", message: "复制失败，请手动选中 token 后复制" });
    }
  };

  const token = result?.consent_token;

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && pending === null) onClose();
      }}
    >
      <div
        className="dialog approval-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="approvalDialogTitle"
        aria-busy={pending !== null}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className={danger ? "dialog-icon danger" : "dialog-icon accent"} aria-hidden="true">
              {danger ? <IconWarning className="i-16" /> : <IconShield className="i-16" />}
            </span>
            <div>
              <h2 id="approvalDialogTitle">{token ? "已批准 · 一次性授权" : "人工审批"}</h2>
              <p>
                {token
                  ? "把下方 token 交给发起请求的 MCP 会话，关闭弹窗后无法再次查看。"
                  : "审批只对当前参数生效，模型不能用同一 token 调换参数或目标。"}
              </p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭审批弹窗"
            onClick={onClose}
            disabled={pending !== null}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        {result !== null ? (
          <div className="approval-result">
            {token ? (
              <>
                <div className="approval-token-box">
                  <span className="approval-token-label">consent_token</span>
                  <code className="approval-token">{token}</code>
                  <button type="button" className="btn btn-soft" onClick={() => void copyToken()}>
                    {copied ? "已复制" : "复制"}
                  </button>
                </div>
                <p className="approval-result-note">
                  <IconWarning className="i-13" /> 此 token 只显示一次，请立即交给需要执行该写操作的会话。
                </p>
              </>
            ) : (
              <p className="approval-result-note approval-result-denied">
                <IconCheck className="i-13" /> 审批已拒绝，记录已写入审批库与审计文件。
              </p>
            )}
            {error ? <p className="approval-error">{error.message}</p> : null}
            <div className="dialog-foot">
              <button type="button" className="btn btn-primary" onClick={onClose} autoFocus>
                关闭
              </button>
            </div>
          </div>
        ) : (
          <>
            <div className="approval-meta">
              <div>
                <span>工具</span>
                <strong className="mono">{approval.tool}</strong>
              </div>
              <div>
                <span>风险</span>
                <strong className={danger ? "approval-risk-danger" : ""}>
                  {approval.risk === "danger" ? "高危" : approval.risk === "confirm" ? "需确认" : "只读"}
                </strong>
              </div>
              <div>
                <span>操作员</span>
                <strong>{approval.operator}</strong>
              </div>
              <div>
                <span>目标</span>
                <strong className="mono">{approval.target ?? approval.agent_id ?? "—"}</strong>
              </div>
              <div>
                <span>创建时间</span>
                <strong>{formatUnix(approval.created_unix)}</strong>
              </div>
              <div>
                <span>剩余有效期</span>
                <strong className={remaining <= 0 ? "approval-risk-danger" : ""}>
                  {remaining <= 0 ? "已过期" : `剩 ${remaining} 秒`}
                </strong>
              </div>
            </div>

            <div className="approval-summary">
              <span className="approval-block-title">操作摘要</span>
              <p>{approval.summary || "未提供摘要"}</p>
            </div>

            <details className="approval-args">
              <summary>查看完整参数（args_sha256 前 12 位：{approval.args_sha256.slice(0, 12)}）</summary>
              <pre>{JSON.stringify(approval.args, null, 2)}</pre>
            </details>

            {danger ? (
              <div className="field approval-confirm-field">
                <label htmlFor="approvalConfirm">
                  高危确认：手动输入目标 <span className="mono">{approval.target ?? "（缺失）"}</span>
                </label>
                <input
                  id="approvalConfirm"
                  className={confirm.length > 0 && !targetMatches ? "is-invalid" : ""}
                  value={confirm}
                  placeholder="必须与目标完全一致"
                  autoComplete="off"
                  onChange={(event) => setConfirm(event.target.value)}
                />
                <p className={confirm.length > 0 && !targetMatches ? "field-error is-visible" : "field-error"}>
                  目标不一致，审批库会拒绝签发 token。
                </p>
              </div>
            ) : null}

            <div className="field-row approval-field-row">
              <div className="field">
                <label htmlFor="approvalTtl">批准有效期（秒，1–600）</label>
                <input
                  id="approvalTtl"
                  inputMode="numeric"
                  value={ttlText}
                  onChange={(event) => setTtlText(event.target.value)}
                />
                {!ttlValid ? <p className="field-error is-visible">请输入 1 到 600 的整数。</p> : null}
              </div>
              <div className="field">
                <label htmlFor="approvalReason">拒绝原因（拒绝时必填）</label>
                <textarea
                  id="approvalReason"
                  value={reason}
                  placeholder="批准备注可选；拒绝必须说明原因"
                  onChange={(event) => setReason(event.target.value)}
                />
              </div>
            </div>

            {error ? (
              <p className="approval-error" role="alert">
                {error.code}：{error.message}
              </p>
            ) : null}

            <div className="dialog-foot">
              <button
                type="button"
                className="btn btn-ghost"
                onClick={onClose}
                disabled={pending !== null}
                autoFocus
              >
                取消
              </button>
              <button
                type="button"
                className="btn btn-danger-soft"
                onClick={() => void handleDeny()}
                disabled={!canDeny}
              >
                {pending === "deny" ? "拒绝中…" : "拒绝"}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => void handleApprove()}
                disabled={!canApprove}
              >
                {pending === "approve" ? "批准中…" : "批准"}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}