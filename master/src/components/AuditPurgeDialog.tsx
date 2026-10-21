// 清理历史审计记录确认弹窗：审计页唯一的破坏性入口，必须二次确认。
//
// 只负责收集「保留最近多少天」并做前端校验；真正的 DELETE 请求由父级发起。
// 视觉复用 pic/index.html 的 #killModal 结构（.kill-target / .kill-warning / .dialog-sm）。
import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  MAX_RETENTION_DAYS,
  MIN_RETENTION_DAYS,
  parseRetentionDays,
} from "../lib/auditActions";
import { formatDateTime } from "../lib/timeFormat";
import { IconClose, IconWarning } from "./icons";

/** 默认保留天数：与 teamserver 审计清理默认值 90 天一致。 */
const DEFAULT_RETENTION_DAYS = 90;

/** 1 天的毫秒数，用于把「保留天数」换算成截止时间。 */
const DAY_MS = 86_400_000;

/** 组件入参。 */
export interface AuditPurgeDialogProps {
  /** 父级清理请求是否进行中；true 时禁用关闭与确认 */
  purging: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交合法天数；父级负责发真实 DELETE 请求 */
  onConfirm: (days: number) => void;
}

/** 清理历史审计记录确认弹窗。父级只在打开时挂载，关闭即销毁并重置输入。 */
export function AuditPurgeDialog({
  purging,
  onClose,
  onConfirm,
}: AuditPurgeDialogProps) {
  // 输入草稿：保留最近多少天，默认 90
  const [draft, setDraft] = useState(String(DEFAULT_RETENTION_DAYS));
  // 前端校验错误；null 表示当前输入合法或尚未提交
  const [error, setError] = useState<string | null>(null);
  // 取消按钮：打开时默认聚焦，避免回车误触破坏性操作
  const cancelBtn = useRef<HTMLButtonElement>(null);

  // 打开后聚焦取消按钮（安全默认项）。
  useEffect(() => {
    cancelBtn.current?.focus();
  }, []);

  // Esc 关闭；请求进行中不允许关闭，避免结果丢失。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !purging) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, purging]);

  // 当前输入对应的合法天数；null 表示非法
  const days = parseRetentionDays(draft);

  // 预计截止时间：仅用于让操作员确认清理范围，最终以服务端返回的 cutoff 为准。
  const cutoff = useMemo(() => {
    if (days === null) return null;
    return formatDateTime(new Date(Date.now() - days * DAY_MS).toISOString());
  }, [days]);

  /** 表单提交：先做前端校验，再交给父级发真实请求。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (purging) return;
    const parsed = parseRetentionDays(draft);
    if (parsed === null) {
      setError(`请输入 ${MIN_RETENTION_DAYS}–${MAX_RETENTION_DAYS} 之间的整数天数`);
      return;
    }
    onConfirm(parsed);
  };

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !purging) onClose();
      }}
    >
      <div
        className="dialog dialog-sm audit-purge-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="auditPurgeTitle"
        aria-describedby="auditPurgeWarning"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="auditPurgeTitle">清理历史审计记录？</h2>
              <p>删除截止时间之前的记录，操作不可撤销。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭清理确认"
            onClick={onClose}
            disabled={purging}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form onSubmit={handleSubmit} noValidate>
          <div className="audit-purge-body">
            <div className="field">
              <label htmlFor="auditRetentionDays">保留最近</label>
              <div className="audit-retention-row">
                <input
                  id="auditRetentionDays"
                  type="number"
                  min={MIN_RETENTION_DAYS}
                  max={MAX_RETENTION_DAYS}
                  step={1}
                  inputMode="numeric"
                  value={draft}
                  disabled={purging}
                  className={error ? "is-invalid" : ""}
                  aria-invalid={error ? "true" : undefined}
                  aria-describedby={error ? "auditRetentionError" : undefined}
                  onChange={(event) => {
                    setDraft(event.target.value);
                    setError(null);
                  }}
                />
                <span className="audit-retention-unit">天</span>
              </div>
              <p className={error ? "field-error is-visible" : "field-error"} id="auditRetentionError">
                {error ?? ""}
              </p>
            </div>

            <div className="audit-purge-cutoff">
              <span>预计截止时间</span>
              <strong className="mono">{cutoff ?? "—"}</strong>
              <p>
                早于该时间的审计记录会被永久删除；当前页面的筛选条件不会限制清理范围。
              </p>
            </div>

            <p className="kill-warning" id="auditPurgeWarning">
              清理动作本身也会写入一条新的审计记录。请确认已备份需要的日志，再执行清理。
            </p>
          </div>

          <div className="dialog-foot">
            <button
              type="button"
              className="btn btn-ghost"
              ref={cancelBtn}
              onClick={onClose}
              disabled={purging}
            >
              取消
            </button>
            <button type="submit" className="btn btn-danger" disabled={purging}>
              {purging ? "清理中…" : "确认清理"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}