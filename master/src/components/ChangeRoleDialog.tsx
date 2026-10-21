// 修改操作员角色弹窗：只允许在 Admin / Operator / Analyst 三档之间切换。
//
// 配置文件内置账号不会走到这里（列表按钮已禁用），因此弹窗只处理运行时账号。
import { useEffect, useState } from "react";
import { IconClose, IconShield } from "./icons";
import { ROLE_OPTIONS, presenceClass, presenceLabel, roleClass, roleLabel } from "../lib/operatorFormat";
import type { ApiOperatorSummary, OperatorRole } from "../lib/operatorTypes";

/** 组件入参。 */
export interface ChangeRoleDialogProps {
  /** 待修改角色的真实操作员摘要 */
  operator: ApiOperatorSummary;
  /** 父级请求是否进行中；true 时禁用提交与关闭 */
  submitting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交新角色 */
  onSubmit: (role: OperatorRole) => void;
}

/** 修改角色弹窗。 */
export function ChangeRoleDialog({
  operator,
  submitting,
  onClose,
  onSubmit,
}: ChangeRoleDialogProps) {
  // 当前选中的角色：默认保持原角色，用户主动切换后才提交
  const [role, setRole] = useState<OperatorRole>(operator.role);

  // Esc 关闭；提交中不允许关闭，避免请求结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, submitting]);

  // 角色未变化时禁用保存，避免无意义的写请求与审计记录
  const unchanged = role === operator.role;
  // 当前角色的一句话说明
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
      <div
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="changeRoleTitle"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconShield className="i-16" />
            </span>
            <div>
              <h2 id="changeRoleTitle">修改操作员角色</h2>
              <p>角色决定该账号可以访问的 REST 接口与操作范围。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭修改角色"
            onClick={onClose}
            disabled={submitting}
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

        <form
          className="listener-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (!submitting && !unchanged) onSubmit(role);
          }}
          noValidate
        >
          <div className="field">
            <span className="field-label">新角色</span>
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
            修改后立即写入 teamserver。配置文件内置账号由 profile 管理，本页不可修改。
          </p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button
              type="submit"
              className="btn btn-primary"
              disabled={submitting || unchanged}
            >
              {submitting ? "保存中…" : unchanged ? "角色未变化" : "保存角色"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
