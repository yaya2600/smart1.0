// 操作员表格单行：5 列字段全部来自 teamserver `/api/v1/operators`。
// 与首页会话行共用 .session-row 的行高、悬停、窄屏卡片规则，保证视觉一致。
import {
  accountSourceDetail,
  accountSourceLabel,
  formatLastSeen,
  presenceClass,
  presenceDetail,
  presenceLabel,
  roleClass,
  roleLabel,
} from "../lib/operatorFormat";
import type { OperatorActionKind } from "../lib/operatorActions";
import type { ApiOperatorSummary } from "../lib/operatorTypes";

/** 单行入参：操作员真实数据 + 行内写操作回调。 */
export interface OperatorRowProps {
  /** teamserver 返回的操作员摘要 */
  operator: ApiOperatorSummary;
  /** 是否来自 profile 配置文件；true 时禁止改角色与删除 */
  profileConfigured: boolean;
  /** 当前行正在执行的写操作；undefined 表示空闲 */
  pending?: OperatorActionKind;
  /** 打开改角色弹窗 */
  onChangeRole: (operator: ApiOperatorSummary) => void;
  /** 强制下线 */
  onLogout: (operator: ApiOperatorSummary) => void;
  /** 打开删除确认弹窗 */
  onDelete: (operator: ApiOperatorSummary) => void;
}

export function OperatorRow({
  operator,
  profileConfigured,
  pending,
  onChangeRole,
  onLogout,
  onDelete,
}: OperatorRowProps) {
  // 同一行任一操作进行中时，三个按钮都禁用，避免并发写同一账号
  const busy = pending !== undefined;
  // 内置账号由 profile 加载，teamserver 拒绝对其改角色/删除
  const locked = profileConfigured;

  return (
    <tr className="session-row operator-row" data-role={operator.role}>
      <td className="col-operator" data-label="操作员">
        <div className="cell-primary">{operator.username}</div>
        <div
          className="cell-secondary"
          title={accountSourceDetail(profileConfigured)}
        >
          {accountSourceLabel(profileConfigured)}
        </div>
      </td>
      <td className="col-role" data-label="角色">
        <span className={`role-pill ${roleClass(operator.role)}`}>
          {roleLabel(operator.role)}
        </span>
        <div className="cell-secondary">{operator.role}</div>
      </td>
      <td className="col-presence" data-label="状态">
        <span className={`presence-pill ${presenceClass(operator.online)}`}>
          {presenceLabel(operator.online)}
        </span>
        <div className="cell-secondary">{presenceDetail(operator.online)}</div>
      </td>
      <td className="col-lastseen" data-label="最后在线">
        <div className="cell-primary" title={operator.last_seen ?? undefined}>
          {formatLastSeen(operator.last_seen)}
        </div>
        <div className="cell-secondary">
          {operator.online ? "当前会话进行中" : "按审计日志推算"}
        </div>
      </td>
      <td className="col-actions" data-label="操作">
        <div className="row-actions" aria-busy={busy}>
          <button
            type="button"
            className="row-action"
            disabled={busy || locked}
            title={locked ? "配置文件内置账号不可在线修改角色" : "修改该操作员的角色"}
            onClick={() => onChangeRole(operator)}
          >
            {pending === "role" ? "保存中…" : "改角色"}
          </button>
          <button
            type="button"
            className={operator.online ? "row-action is-primary" : "row-action"}
            disabled={busy || !operator.online}
            title={operator.online ? "撤销该操作员的全部在线会话" : "该操作员当前不在线"}
            onClick={() => onLogout(operator)}
          >
            {pending === "logout" ? "下线中…" : "强制下线"}
          </button>
          <button
            type="button"
            className="row-action is-danger"
            disabled={busy || locked}
            title={locked ? "配置文件内置账号不可删除" : "永久删除该操作员"}
            onClick={() => onDelete(operator)}
          >
            {pending === "delete" ? "删除中…" : "删除"}
          </button>
        </div>
      </td>
    </tr>
  );
}
