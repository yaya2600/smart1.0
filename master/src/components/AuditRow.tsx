// 审计表格单行：审计日志与会话活动各一个组件。
// 字段全部来自 teamserver；与首页会话行共用 .session-row 的 44px 行高与窄屏卡片规则。
import {
  auditActionLabel,
  auditActorRole,
  auditCommandLabel,
  auditOccurredAgo,
  auditOccurredAt,
  auditParameterSummary,
  auditResultClass,
  auditResultLabel,
  auditTargetDetail,
  auditTargetLabel,
  sessionActivityLabel,
} from "../lib/auditFormat";
import type { AuditRecord, SessionActivityRecord } from "../lib/auditTypes";
import type { KeyboardEvent } from "react";

/** 键盘打开详情：Enter / 空格与鼠标点击等价。 */
function handleRowKey(
  event: KeyboardEvent<HTMLTableRowElement>,
  open: () => void,
): void {
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    open();
  }
}

/** 审计日志单行入参。 */
export interface AuditLogRowProps {
  /** teamserver 返回的审计记录 */
  record: AuditRecord;
  /** 打开详情抽屉 */
  onOpen: (record: AuditRecord) => void;
}

/** 审计日志表格单行。 */
export function AuditLogRow({ record, onOpen }: AuditLogRowProps) {
  const open = () => onOpen(record);

  return (
    <tr
      className="session-row audit-row"
      data-record-id={record.id}
      data-action={record.action}
      data-result={record.result_status}
      tabIndex={0}
      onClick={open}
      onKeyDown={(event) => handleRowKey(event, open)}
    >
      <td className="col-time" data-label="时间">
        <div className="cell-primary">{auditOccurredAt(record)}</div>
        <div className="cell-secondary">{auditOccurredAgo(record)}</div>
      </td>
      <td className="col-actor" data-label="操作员">
        <div className="cell-primary" title={record.actor}>
          {record.actor}
        </div>
        <div className="cell-secondary">{auditActorRole(record.actor)}</div>
      </td>
      <td className="col-action" data-label="动作">
        <div className="cell-primary" title={record.action}>
          {auditActionLabel(record.action)}
        </div>
        <div className="cell-secondary mono">{record.action}</div>
      </td>
      <td className="col-target" data-label="对象">
        <div className="cell-primary mono" title={auditTargetLabel(record)}>
          {auditTargetLabel(record)}
        </div>
        <div className="cell-secondary" title={auditTargetDetail(record)}>
          {auditTargetDetail(record)}
        </div>
      </td>
      <td className="col-result" data-label="结果">
        <span className={`audit-status ${auditResultClass(record.result_status)}`}>
          {auditResultLabel(record.result_status)}
        </span>
      </td>
      <td className="col-command" data-label="命令">
        <div className="cell-primary mono" title={auditCommandLabel(record)}>
          {auditCommandLabel(record)}
        </div>
        <div className="cell-secondary">记录 #{record.id}</div>
      </td>
    </tr>
  );
}

/** 会话活动单行入参。 */
export interface SessionActivityRowProps {
  /** teamserver 返回的会话活动记录 */
  record: SessionActivityRecord;
  /** 打开详情抽屉 */
  onOpen: (record: SessionActivityRecord) => void;
}

/** 会话活动表格单行。 */
export function SessionActivityRow({ record, onOpen }: SessionActivityRowProps) {
  const open = () => onOpen(record);
  const summary = auditParameterSummary(record.parameters);

  return (
    <tr
      className="session-row activity-row"
      data-record-id={record.id}
      data-activity={record.activity}
      data-result={record.result_status}
      tabIndex={0}
      onClick={open}
      onKeyDown={(event) => handleRowKey(event, open)}
    >
      <td className="col-time" data-label="时间">
        <div className="cell-primary">{auditOccurredAt(record)}</div>
        <div className="cell-secondary">{auditOccurredAgo(record)}</div>
      </td>
      <td className="col-operator" data-label="操作员">
        <div className="cell-primary" title={record.operator}>
          {record.operator}
        </div>
        <div className="cell-secondary">操作员</div>
      </td>
      <td className="col-activity" data-label="活动">
        <div className="cell-primary" title={record.activity}>
          {sessionActivityLabel(record.activity)}
        </div>
        <div className="cell-secondary mono">{record.activity}</div>
      </td>
      <td className="col-result" data-label="结果">
        <span className={`audit-status ${auditResultClass(record.result_status)}`}>
          {auditResultLabel(record.result_status)}
        </span>
      </td>
      <td className="col-params" data-label="参数">
        <div className="cell-primary audit-params" title={summary}>
          {summary}
        </div>
        <div className="cell-secondary">记录 #{record.id}</div>
      </td>
    </tr>
  );
}