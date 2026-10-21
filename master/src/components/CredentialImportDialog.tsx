// 导入凭证弹窗：字段对齐 teamserver `POST /api/v1/credentials`。
//
// 只有名称与明文必填；主机、协议、端口、域、密钥类型都是可选来源信息。
// 表单不会回显明文，提交成功后由父级刷新列表并提示新记录 ID。
import { useEffect, useState, type FormEvent } from "react";
import { parsePort } from "../lib/credentialActions";
import type { CredentialImportInput } from "../lib/credentialTypes";
import { IconClose, IconKey } from "./icons";

/** 表单字段键；用于错误定位与输入时清除错误。 */
type FieldKey = "name" | "content" | "port";

/** 字段错误集合；没有错误的字段不出现。 */
type FieldErrors = Partial<Record<FieldKey, string>>;

/** 通用输入字段：统一 label、错误提示与无障碍属性。 */
function FormField({
  id,
  label,
  value,
  onChange,
  error,
  required = false,
  placeholder,
  hint,
  mono = false,
  multiline = false,
  autoFocus = false,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (next: string) => void;
  error?: string;
  required?: boolean;
  placeholder?: string;
  hint?: string;
  mono?: boolean;
  multiline?: boolean;
  autoFocus?: boolean;
}) {
  const errorId = `${id}Error`;
  const className = [mono ? "mono" : "", error ? "is-invalid" : ""].filter(Boolean).join(" ");
  return (
    <div className="field">
      <label htmlFor={id}>
        {label}
        {required ? <span className="req">必填</span> : null}
      </label>
      {multiline ? (
        <textarea
          id={id}
          className={className}
          value={value}
          placeholder={placeholder}
          spellCheck={false}
          autoFocus={autoFocus}
          rows={3}
          aria-describedby={error ? errorId : undefined}
          aria-invalid={error ? "true" : undefined}
          onChange={(event) => onChange(event.target.value)}
        />
      ) : (
        <input
          id={id}
          type="text"
          className={className}
          value={value}
          placeholder={placeholder}
          spellCheck={false}
          autoFocus={autoFocus}
          aria-describedby={error ? errorId : undefined}
          aria-invalid={error ? "true" : undefined}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
      {hint && !error ? <p className="form-hint">{hint}</p> : null}
      <p className={error ? "field-error is-visible" : "field-error"} id={errorId}>
        {error ?? ""}
      </p>
    </div>
  );
}

/** 组件入参。 */
export interface CredentialImportDialogProps {
  /** 父级导入请求是否进行中；true 时禁用提交与关闭 */
  submitting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交合法表单 */
  onSubmit: (input: CredentialImportInput) => void;
}

/** 导入凭证弹窗。父级只在打开时挂载，关闭即销毁并重置表单。 */
export function CredentialImportDialog({
  submitting,
  onClose,
  onSubmit,
}: CredentialImportDialogProps) {
  const [name, setName] = useState("");
  const [content, setContent] = useState("");
  const [secretKind, setSecretKind] = useState("");
  const [host, setHost] = useState("");
  const [protocol, setProtocol] = useState("");
  const [port, setPort] = useState("");
  const [domain, setDomain] = useState("");
  const [errors, setErrors] = useState<FieldErrors>({});

  // Esc 关闭；提交中不允许关闭，避免请求结果丢失。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, submitting]);

  /** 输入变化时清除该字段的旧错误。 */
  const clearError = (key: FieldKey) => {
    setErrors((previous) => {
      if (!previous[key]) return previous;
      const next = { ...previous };
      delete next[key];
      return next;
    });
  };

  /** 校验必填项与端口范围；返回 true 表示可以提交。 */
  const validate = (): boolean => {
    const next: FieldErrors = {};
    if (!name.trim()) {
      next.name = "请输入凭证主体名称";
    }
    if (content.length === 0) {
      next.content = "请输入凭证明文或哈希";
    }
    try {
      parsePort(port);
    } catch (err) {
      next.port = err instanceof Error ? err.message : "端口格式不正确";
    }
    setErrors(next);
    return Object.keys(next).length === 0;
  };

  /** 表单提交：先校验，再交给父级发真实 REST 请求。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (submitting || !validate()) return;
    onSubmit({ name, content, secretKind, host, protocol, port, domain });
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
        className="dialog credential-import-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="credentialImportTitle"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconKey className="i-16" />
            </span>
            <div>
              <h2 id="credentialImportTitle">导入凭证</h2>
              <p>写入后会归到合成来源「外部导入」，并立即出现在凭证列表中。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭导入凭证"
            onClick={onClose}
            disabled={submitting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <FormField
            id="credentialName"
            label="凭证主体"
            required
            autoFocus
            value={name}
            placeholder="例如：CORP\\jdoe"
            error={errors.name}
            onChange={(next) => {
              setName(next);
              clearError("name");
            }}
          />

          <FormField
            id="credentialContent"
            label="明文或哈希"
            required
            multiline
            mono
            value={content}
            placeholder="密码、LM:NT 哈希、票据或密钥"
            hint="内容只在本次提交中发送；列表与详情默认脱敏。"
            error={errors.content}
            onChange={(next) => {
              setContent(next);
              clearError("content");
            }}
          />

          <div className="field-row credential-field-row">
            <FormField
              id="credentialHost"
              label="来源主机"
              value={host}
              placeholder="10.0.0.5"
              onChange={setHost}
            />
            <FormField
              id="credentialPort"
              label="端口"
              value={port}
              placeholder="445"
              error={errors.port}
              onChange={(next) => {
                setPort(next);
                clearError("port");
              }}
            />
          </div>

          <div className="field-row credential-field-row">
            <FormField
              id="credentialProtocol"
              label="协议"
              value={protocol}
              placeholder="smb / winrm / ldap"
              onChange={setProtocol}
            />
            <FormField
              id="credentialSecretKind"
              label="密钥类型"
              value={secretKind}
              placeholder="password / hash"
              onChange={setSecretKind}
            />
          </div>

          <FormField
            id="credentialDomain"
            label="AD 域"
            value={domain}
            placeholder="CORP"
            onChange={setDomain}
          />

          <p className="form-note">
            teamserver 当前没有删除凭证的接口；导入的记录会保留在凭证仓库中，请确认内容后再提交。
          </p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "导入中…" : "导入凭证"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}