// 审计详情抽屉：展示一条审计日志或会话活动的完整字段与原始参数 JSON。
//
// 数据只读；打开时聚焦关闭按钮，Esc 或点击遮罩关闭。
import { useEffect, useRef } from "react";
import {
  auditActionLabel,
  auditActorRole,
  auditOccurredAt,
  auditParameterSummary,
  auditParametersJson,
  auditResultClass,
  auditResultLabel,
  auditTargetLabel,
  EMPTY_TEXT,
  sessionActivityLabel,
} from "../lib/auditFormat";
import type { AuditRecord, SessionActivityRecord } from "../lib/auditTypes";
import { IconClose, IconList } from "./icons";

/** 抽屉当前展示的记录：审计日志或会话活动二选一。 */
export type AuditDetailSelection =
  | { kind: "audit"; record: AuditRecord }
  | { kind: "activity"; record: SessionActivityRecord };

/** 详情抽屉入参。 */
export interface AuditDetailDrawerProps {
  /** 当前选中的记录 */
  detail: AuditDetailSelection;
  /** 关闭抽屉 */
  onClose: () => void;
}

/** 审计详情抽屉。父级只在有选中记录时挂载，关闭即卸载。 */
export function AuditDetailDrawer({ detail, onClose }: AuditDetailDrawerProps) {
  const closeBtn = useRef<HTMLButtonElement>(null);
  const record = detail.record;
  const isAudit = detail.kind === "audit";

  // 打开时聚焦关闭按钮，键盘用户可直接 Esc 退出。
  useEffect(() => {
    closeBtn.current?.focus();
  }, []);

  // Esc 关闭抽屉。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  const title = isAudit
    ? auditActionLabel(detail.record.action)
    : sessionActivityLabel(detail.record.activity);
  const actor = isAudit ? detail.record.actor : detail.record.operator;
  const parametersJson = auditParametersJson(record.parameters);
  const parameterSummary = auditParameterSummary(record.parameters);

  return (
    <div className="overlay drawer-overlay is-open" aria-hidden="false">
      <div className="drawer-scrim" onClick={onClose} />
      <aside
        className="drawer audit-detail-drawer"
        role="dialog"
        aria-modal="true"
        aria-labelledby="auditDetailTitle"
      >
        <header className="drawer-head">
          <div className="drawer-title-wrap">
            <div className="drawer-title-line">
              <IconList className="i-16" />
              <h2 id="auditDetailTitle">#{record.id} · {title}</h2>
              <span className={`audit-status ${auditResultClass(record.result_status)}`}>
                {auditResultLabel(record.result_status)}
              </span>
            </div>
            <p className="drawer-sub">
              <span>{actor}</span>
              <span className="drawer-sub-sep">·</span>
              <span>{isAudit ? "审计日志" : "会话活动"}</span>
              <span className="drawer-sub-sep">·</span>
              <span>{auditOccurredAt(record)}</span>
            </p>
          </div>
          <button
            type="button"
            className="icon-btn"
            ref={closeBtn}
            aria-label="关闭审计详情"
            onClick={onClose}
          >
            <IconClose className="i-16" />
          </button>
        </header>

        <div className="drawer-body">
          <section className="drawer-section">
            <h3>基本信息</h3>
            <dl className="info-grid audit-info-grid">
              <div>
                <dt>记录编号</dt>
                <dd className="mono">#{record.id}</dd>
              </div>
              {isAudit ? (
                <>
                  <div>
                    <dt>执行主体</dt>
                    <dd>{detail.record.actor}</dd>
                  </div>
                  <div>
                    <dt>主体类型</dt>
                    <dd>{auditActorRole(detail.record.actor)}</dd>
                  </div>
                  <div>
                    <dt>动作</dt>
                    <dd className="mono audit-wrap">{detail.record.action}</dd>
                  </div>
                  <div>
                    <dt>对象类型</dt>
                    <dd>{detail.record.target_kind || EMPTY_TEXT}</dd>
                  </div>
                  <div>
                    <dt>对象标识</dt>
                    <dd className="mono audit-wrap">{auditTargetLabel(detail.record)}</dd>
                  </div>
                  <div>
                    <dt>Agent ID</dt>
                    <dd className="mono">{detail.record.agent_id || EMPTY_TEXT}</dd>
                  </div>
                  <div>
                    <dt>命令</dt>
                    <dd className="mono audit-wrap">{detail.record.command || EMPTY_TEXT}</dd>
                  </div>
                  <div>
                    <dt>结果</dt>
                    <dd>{auditResultLabel(detail.record.result_status)}</dd>
                  </div>
                  <div>
                    <dt>发生时间</dt>
                    <dd>{auditOccurredAt(detail.record)}</dd>
                  </div>
                </>
              ) : (
                <>
                  <div>
                    <dt>操作员</dt>
                    <dd>{detail.record.operator}</dd>
                  </div>
                  <div>
                    <dt>活动</dt>
                    <dd className="mono audit-wrap">{detail.record.activity}</dd>
                  </div>
                  <div>
                    <dt>结果</dt>
                    <dd>{auditResultLabel(detail.record.result_status)}</dd>
                  </div>
                  <div>
                    <dt>发生时间</dt>
                    <dd>{auditOccurredAt(detail.record)}</dd>
                  </div>
                </>
              )}
            </dl>
          </section>

          <section className="drawer-section">
            <div className="audit-param-head">
              <h3>参数</h3>
              <span className="audit-param-summary" title={parameterSummary}>
                {parameterSummary}
              </span>
            </div>
            {parametersJson ? (
              <pre className="audit-json">{parametersJson}</pre>
            ) : (
              <p className="audit-empty-line">该记录没有附加参数。</p>
            )}
          </section>

          <section className="drawer-section">
            <p className="audit-readonly-note">
              数据来自 teamserver 审计表，页面只读。对象标识与 Agent ID 均按服务端原值展示。
            </p>
          </section>
        </div>
      </aside>
    </div>
  );
}