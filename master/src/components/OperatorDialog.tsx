// 新建操作员弹窗：字段与校验对齐 teamserver `POST /api/v1/operators`。
//
// 视觉沿用 pic/index.html 的 #listenerModal（476px 卡片、表单分组、底部操作条）。
// 角色按钮组使用三列布局，文案直接对应 RBAC 权限，避免用户误选高权限角色。
import { useEffect, useState, type FormEvent } from "react";
import { IconClose, IconUsers } from "./icons";
import type { OperatorCreateInput } from "../lib/operatorActions";
import { ROLE_OPTIONS, roleLabel } from "../lib/operatorFormat";
import type { OperatorRole } from "../lib/operatorTypes";

/** 表单字段键；用于错误定位与输入时清除错误。 */
type FieldKey = "username" | "password" | "confirm";

/** 字段错误集合；没有错误的字段不出现。 */
type FieldErrors = Partial<Record<FieldKey, string>>;

/** 通用文本字段：统一 label、错误提示、密码类型与无障碍属性。 */
function TextField({
  id,
  label,
  value,
  onChange,
  error,
  required = false,
  placeholder,
  mono = false,
  type = "text",
  autoComplete = "off",
  autoFocus = false,
  hint,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (next: string) => void;
  error?: string;
  required?: boolean;
  placeholder?: string;
  mono?: boolean;
  type?: "text" | "password";
  autoComplete?: string;
  autoFocus?: boolean;
  hint?: string;
}) {
  const errorId = `${id}Error`;
  return (
    <div className="field">
      <label htmlFor={id}>
        {label}
        {required ? <span className="req">必填</span> : null}
      </label>
      <input
        id={id}
        type={type}
        className={[mono ? "mono" : "", error ? "is-invalid" : ""].filter(Boolean).join(" ")}
        value={value}
        placeholder={placeholder}
        autoComplete={autoComplete}
        spellCheck={false}
        autoFocus={autoFocus}
        aria-describedby={error ? errorId : undefined}
        aria-invalid={error ? "true" : undefined}
        onChange={(event) => onChange(event.target.value)}
      />
      {hint && !error ? <p className="form-hint">{hint}</p> : null}
      <p className={error ? "field-error is-visible" : "field-error"} id={errorId}>
        {error ?? ""}
      </p>
    </div>
  );
}

/** 组件入参。 */
export interface OperatorDialogProps {
  /** 父级创建请求是否进行中；true 时禁用提交与关闭 */
  submitting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交合法表单 */
  onSubmit: (input: OperatorCreateInput) => void;
}

/** 新建操作员弹窗。父级只在打开时挂载，关闭即销毁并重置表单。 */
export function OperatorDialog({ submitting, onClose, onSubmit }: OperatorDialogProps) {
  // 用户名
  const [username, setUsername] = useState("");
  // 登录密码
  const [password, setPassword] = useState("");
  // 确认密码
  const [confirm, setConfirm] = useState("");
  // 初始角色：默认最小权限的分析员，避免无意创建管理员
  const [role, setRole] = useState<OperatorRole>("Analyst");
  // 字段错误
  const [errors, setErrors] = useState<FieldErrors>({});

  // Esc 关闭；提交中不允许关闭，避免请求结果丢失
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

  /** 校验必填项与两次密码一致性；返回 true 表示可以提交。 */
  const validate = (): boolean => {
    const next: FieldErrors = {};
    if (!username.trim()) {
      next.username = "请输入操作员用户名";
    }
    if (!password.trim()) {
      next.password = "请输入登录密码";
    }
    if (!confirm.trim()) {
      next.confirm = "请再次输入密码";
    } else if (confirm !== password) {
      next.confirm = "两次输入的密码不一致";
    }
    setErrors(next);
    return Object.keys(next).length === 0;
  };

  /** 表单提交：先校验，再交给父级发真实 REST 请求。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (submitting || !validate()) return;
    onSubmit({
      username: username.trim(),
      password,
      role,
    });
  };

  // 当前角色的一句话说明，随按钮切换即时更新
  const roleHint =
    ROLE_OPTIONS.find((option) => option.value === role)?.description ?? "选择该操作员的权限范围。";

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !submitting) onClose();
      }}
    >
      <div className="dialog" role="dialog" aria-modal="true" aria-labelledby="operatorDialogTitle">
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconUsers className="i-16" />
            </span>
            <div>
              <h2 id="operatorDialogTitle">新建操作员</h2>
              <p>账号创建后立即生效，可在列表中修改角色或强制下线。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭新建操作员"
            onClick={onClose}
            disabled={submitting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <TextField
            id="operatorUsername"
            label="用户名"
            required
            autoFocus
            value={username}
            placeholder="例如：night-ops"
            error={errors.username}
            onChange={(next) => {
              setUsername(next);
              clearError("username");
            }}
          />

          <TextField
            id="operatorPassword"
            label="登录密码"
            required
            type="password"
            autoComplete="new-password"
            value={password}
            placeholder="输入初始密码"
            hint="密码只用于操作员登录；teamserver 保存 Argon2 摘要，不保存明文。"
            error={errors.password}
            onChange={(next) => {
              setPassword(next);
              clearError("password");
            }}
          />

          <TextField
            id="operatorConfirm"
            label="确认密码"
            required
            type="password"
            autoComplete="new-password"
            value={confirm}
            placeholder="再次输入密码"
            error={errors.confirm}
            onChange={(next) => {
              setConfirm(next);
              clearError("confirm");
            }}
          />

          <div className="field">
            <span className="field-label">角色</span>
            <div className="proto-group operator-role-group" role="group" aria-label="操作员角色">
              {ROLE_OPTIONS.map((option) => {
                const active = option.value === role;
                return (
                  <button
                    key={option.value}
                    type="button"
                    className={active ? "proto-btn is-active" : "proto-btn"}
                    aria-pressed={active}
                    onClick={() => setRole(option.value)}
                  >
                    {option.label}
                  </button>
                );
              })}
            </div>
            <p className="form-hint operator-role-hint">{roleHint}</p>
          </div>

          <p className="form-note">
            当前选择：{roleLabel(role)}。创建后如需调整权限，可在列表中使用「改角色」。
          </p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "创建中…" : "创建操作员"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
