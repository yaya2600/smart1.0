// 凭证详情弹窗：默认脱敏，用户主动点击后才显示明文。
//
// 打开时再请求一次 `/api/v1/credentials/{id}`，确保看到的是最新记录；
// 请求失败时回落到列表快照，并在弹窗内提示，不阻断查看。
import { useEffect, useRef, useState } from "react";
import { fetchCredential } from "../lib/credentialActions";
import {
  credentialCapturedAt,
  credentialOperator,
  credentialPattern,
  credentialSecretKind,
  credentialSourceDetail,
  credentialSourceLabel,
  maskedCredentialContent,
  metadataEntries,
  metadataText,
  plainCredentialContent,
} from "../lib/credentialFormat";
import type { ApiCredentialSummary } from "../lib/credentialTypes";
import { IconClose, IconKey, IconWarning } from "./icons";

/** 组件入参。 */
export interface CredentialDetailDialogProps {
  /** 列表中的凭证快照；详情请求返回前先展示它 */
  credential: ApiCredentialSummary;
  /** 关闭弹窗 */
  onClose: () => void;
}

/** 凭证详情弹窗。父级按 id 挂载，切换记录时自动重建并重置脱敏状态。 */
export function CredentialDetailDialog({ credential, onClose }: CredentialDetailDialogProps) {
  // 详情接口返回的最新记录；null 表示仍在请求
  const [detail, setDetail] = useState<ApiCredentialSummary | null>(null);
  // 详情请求错误；失败时继续展示列表快照
  const [error, setError] = useState<string | null>(null);
  // 是否已主动显示明文
  const [revealed, setRevealed] = useState(false);
  const closeBtn = useRef<HTMLButtonElement>(null);

  // 打开时聚焦关闭按钮，键盘用户可直接 Esc 退出。
  useEffect(() => {
    closeBtn.current?.focus();
  }, []);

  // Esc 关闭弹窗。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  // 拉取最新详情；卸载后不再写 state。
  useEffect(() => {
    let cancelled = false;
    void fetchCredential(credential.id)
      .then((fresh) => {
        if (!cancelled) setDetail(fresh);
      })
      .catch((err) => {
        if (cancelled) return;
        setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      cancelled = true;
    };
  }, [credential.id]);

  // 详情未返回前使用列表快照，保证弹窗立即有内容。
  const record = detail ?? credential;
  const metadata = metadataEntries(record.metadata);
  const domain = metadataText(record.metadata, "domain");

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        className="dialog credential-detail-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="credentialDetailTitle"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconKey className="i-16" />
            </span>
            <div>
              <h2 id="credentialDetailTitle">{record.name}</h2>
              <p>
                {credentialSourceLabel(record.agent_id)} · {credentialSourceDetail(record)}
              </p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭凭证详情"
            ref={closeBtn}
            onClick={onClose}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="credential-detail-body">
          {/* 详情请求失败：保留快照内容，同时说明不是最新数据 */}
          {error ? (
            <div className="credential-alert" role="alert">
              <IconWarning className="i-14" />
              <span>详情接口读取失败，当前显示列表快照：{error}</span>
            </div>
          ) : null}

          <section className="drawer-section">
            <h3>基本信息</h3>
            <dl className="info-grid">
              <div>
                <dt>凭证主体</dt>
                <dd>{record.name}</dd>
              </div>
              <div>
                <dt>来源</dt>
                <dd>{credentialSourceLabel(record.agent_id)}</dd>
              </div>
              <div>
                <dt>捕获时间</dt>
                <dd className="mono">{credentialCapturedAt(record)}</dd>
              </div>
              <div>
                <dt>操作员</dt>
                <dd>{credentialOperator(record)}</dd>
              </div>
              <div>
                <dt>命中规则</dt>
                <dd>{credentialPattern(record)}</dd>
              </div>
              <div>
                <dt>密钥类型</dt>
                <dd>{credentialSecretKind(record)}</dd>
              </div>
              <div>
                <dt>AD 域</dt>
                <dd>{domain ?? "—"}</dd>
              </div>
              <div>
                <dt>任务 ID</dt>
                <dd className="mono">{record.task_id ?? "—"}</dd>
              </div>
            </dl>
          </section>

          <section className="drawer-section">
            <h3>捕获上下文</h3>
            {record.command_line ? (
              <pre className="credential-command">{record.command_line}</pre>
            ) : (
              <p className="credential-empty-line">该记录来自外部导入，没有关联命令行。</p>
            )}
          </section>

          <section className="drawer-section">
            <div className="credential-secret-head">
              <h3>凭证明文</h3>
              <button
                type="button"
                className={revealed ? "row-action" : "row-action is-primary"}
                onClick={() => setRevealed((previous) => !previous)}
              >
                {revealed ? "隐藏明文" : "显示明文"}
              </button>
            </div>
            <code className="credential-secret-value">
              {revealed ? plainCredentialContent(record) : maskedCredentialContent(record)}
            </code>
            <p className="credential-secret-note">
              明文来自 teamserver，仅在本窗口渲染；关闭弹窗后恢复脱敏。
            </p>
          </section>

          {metadata.length > 0 ? (
            <section className="drawer-section">
              <h3>元数据</h3>
              <dl className="info-grid credential-meta-grid">
                {metadata.map((entry) => (
                  <div key={entry.key}>
                    <dt>{entry.key}</dt>
                    <dd>{entry.value}</dd>
                  </div>
                ))}
              </dl>
            </section>
          ) : null}
        </div>

        <div className="dialog-foot">
          <button type="button" className="btn btn-soft" onClick={onClose}>
            关闭
          </button>
        </div>
      </div>
    </div>
  );
}