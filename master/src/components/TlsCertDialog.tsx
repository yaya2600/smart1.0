// HTTPS 监听器证书热加载弹窗。
//
// 设计取舍：
// - 证书与私钥只在内存中停留，提交后即丢弃，不写 localStorage、不落盘；
// - 前端只做 PEM 段结构校验，真正的解析、有效期与公私钥匹配由 Rust 传输层
//   （smartlink-edge 的 listener_reload_tls）负责；
// - 热加载只影响后续握手，已建立的 agent 连接不会中断，这一点必须在界面上讲清楚。
import { useEffect, useState, type FormEvent } from "react";
import { IconClose, IconLockSmall } from "./icons";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { validateTlsCert } from "../lib/tlsCert";

/** 弹窗入参。 */
export interface TlsCertDialogProps {
  /** 目标监听器；弹窗只对运行中的 HTTPS 监听器开放 */
  listener: ApiListenerSummary;
  /** 父级请求是否进行中；true 时禁止提交与关闭 */
  submitting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交证书与私钥 PEM */
  onSubmit: (certPem: string, keyPem: string) => void;
}

/** 证书热加载弹窗。 */
export function TlsCertDialog({ listener, submitting, onClose, onSubmit }: TlsCertDialogProps) {
  // 服务器证书链 PEM
  const [certPem, setCertPem] = useState("");
  // 对应私钥 PEM
  const [keyPem, setKeyPem] = useState("");
  // 首个校验错误；null 表示暂无错误
  const [error, setError] = useState<string | null>(null);

  // Esc 关闭；提交中不允许关闭，避免结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, submitting]);

  /** 提交前做一次本地结构校验，减少无意义的往返调用。 */
  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (submitting) return;
    const result = validateTlsCert(certPem, keyPem);
    if (!result.ok) {
      setError(result.message);
      return;
    }
    setError(null);
    onSubmit(certPem.trim(), keyPem.trim());
  };

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !submitting) onClose();
      }}
    >
      <div
        className="dialog tls-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="tlsCertTitle"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconLockSmall className="i-16" />
            </span>
            <div>
              <h2 id="tlsCertTitle">热加载 TLS 证书</h2>
              <p>证书只会替换后续握手的凭据，已建立的 agent 连接保持不动。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭证书弹窗"
            onClick={onClose}
            disabled={submitting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form className="listener-form tls-form" onSubmit={handleSubmit} noValidate>
          <div className="kill-target">
            <span className="cell-secondary">监听器</span>
            <span className="mono">{listener.name}</span>
            <span className="listener-status is-running">运行中</span>
            <span className="cell-secondary">HTTPS</span>
          </div>

          <div className="field">
            <label htmlFor="tlsCertPem">服务器证书 PEM</label>
            <textarea
              id="tlsCertPem"
              className="mono"
              rows={7}
              spellCheck={false}
              autoFocus
              placeholder={"-----BEGIN CERTIFICATE-----\n...\n-----END CERTIFICATE-----"}
              value={certPem}
              onChange={(event) => {
                setCertPem(event.target.value);
                setError(null);
              }}
            />
          </div>

          <div className="field">
            <label htmlFor="tlsKeyPem">私钥 PEM</label>
            <textarea
              id="tlsKeyPem"
              className="mono"
              rows={7}
              spellCheck={false}
              placeholder={"-----BEGIN PRIVATE KEY-----\n...\n-----END PRIVATE KEY-----"}
              value={keyPem}
              onChange={(event) => {
                setKeyPem(event.target.value);
                setError(null);
              }}
            />
          </div>

          {error ? (
            <p className="settings-error tls-error" role="alert">
              {error}
            </p>
          ) : null}

          <p className="form-note">
            证书和私钥只保存在本次请求的内存里，提交成功后即从界面丢弃；应用进程
            不会把它们写进 profile。请确保私钥与证书匹配，否则服务端会返回证书错误。
          </p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "应用中…" : "应用证书"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
