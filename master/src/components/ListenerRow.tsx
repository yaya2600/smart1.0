// 监听器表格单行：7 列字段全部来自 Core 的 listener_list 返回值。
// 与首页会话行共用 .session-row 的行高、悬停、窄屏卡片规则，保证两页视觉一致。
//
// 行内写操作对应 Tauri command：
// - 启动 / 停止 → listener_toggle
// - 编辑        → listener_update（弹窗由页面层打开，保存时整体替换配置）
// - 删除        → listener_delete（运行中的会先停止）
// - 证书        → listener_reload_tls（只对运行中的 HTTPS 监听器开放）
import { Copy, Download } from "lucide-react";
import {
  bindAddress,
  bindTransport,
  exposureLabel,
  isListenerRunning,
  isListenerTls,
  listenerStatus,
  protocolClass,
  protocolDetail,
  protocolLabel,
  runtimeMeta,
  runtimeMode,
  stateDetail,
  targetAddress,
  targetMeta,
  tlsCertBadge,
} from "../lib/listenerFormat";
import type { ListenerActionKind } from "../lib/listenerActions";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { Button } from "./ui/button";
import { TableRow, TableCell } from "./ui/table";

/** 单行入参：监听器摘要 + 行内写操作回调。 */
export interface ListenerRowProps {
  /** Core 返回的监听器摘要 */
  listener: ApiListenerSummary;
  /** 当前行正在执行的写操作；undefined 表示空闲 */
  pending?: ListenerActionKind;
  /** 启动监听器 */
  onStart: (name: string) => void;
  /** 停止监听器 */
  onStop: (name: string) => void;
  /** 打开编辑弹窗 */
  onEdit: (listener: ApiListenerSummary) => void;
  /** 打开删除确认弹窗 */
  onDelete: (listener: ApiListenerSummary) => void;
  /** 打开证书热加载弹窗 */
  onReloadTls: (listener: ApiListenerSummary) => void;
  /** 复制证书 SHA-256 指纹 */
  onCopyFingerprint?: (listener: ApiListenerSummary, fingerprint: string) => void;
  /** 一键导出证书 PEM 文件 */
  onExportCert?: (listener: ApiListenerSummary) => void;
}

export function ListenerRow({
  listener,
  pending,
  onStart,
  onStop,
  onEdit,
  onDelete,
  onReloadTls,
  onCopyFingerprint,
  onExportCert,
}: ListenerRowProps) {
  const status = listenerStatus(listener);
  // 真实错误单独着色；无错误时保持普通辅助文本
  const hasError = Boolean(listener.state?.last_error?.trim());
  const target = targetAddress(listener);
  const bind = bindAddress(listener);
  // 运行中显示「停止」，其余状态（未启动/已停止/异常）显示「启动」
  const running = isListenerRunning(listener);
  // 同一行任一操作进行中时，所有按钮都禁用，避免并发写同一监听器
  const busy = pending !== undefined;
  // 证书热加载的前置条件：运行中 + HTTPS；两项都不满足时按钮禁用
  const tls = isListenerTls(listener);
  const certBadge = tlsCertBadge(listener);
  const certToneClass =
    certBadge?.tone === "danger"
      ? "text-rose-500 font-medium"
      : certBadge?.tone === "warn"
        ? "text-amber-500 font-medium"
        : "opacity-80";
  const certDisabled = busy || !running || !tls;
  // 禁用原因要具体：未运行与明文 HTTP 是两种不同的限制
  const certHint = !running
    ? "只有运行中的 HTTPS 监听器才能热加载证书"
    : !tls
      ? "明文 HTTP 监听器没有证书可换"
      : "热加载服务器证书，只影响后续握手";

  return (
    <TableRow
      className="session-row listener-row"
      data-protocol={listener.protocol}
      data-status={listener.state?.status ?? ""}
    >
      <TableCell className="col-name" data-label="监听器">
        <div className="cell-primary">{listener.name}</div>
        <div className="cell-secondary">{exposureLabel(listener)}</div>
      </TableCell>
      <TableCell className="col-proto" data-label="协议">
        <span className={`ui-badge listener-proto ${protocolClass(listener.protocol)}`}>
          {protocolLabel(listener.protocol)}
        </span>
        {certBadge ? (
          <div className="cell-secondary mt-0.5 flex flex-wrap items-center gap-1" title={certBadge.tooltip}>
            <span>TLS · {certBadge.sourceLabel}</span>
            <span className={certToneClass}>({certBadge.expiryLabel})</span>
            {onCopyFingerprint ? (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-5 px-1 text-[11px]"
                title={`点击复制 SHA-256 指纹：\n${certBadge.fingerprint}`}
                onClick={() => onCopyFingerprint(listener, certBadge.fingerprint)}
              >
                <Copy className="size-3" />
                指纹
              </Button>
            ) : null}
            {onExportCert ? (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-5 px-1 text-[11px]"
                title="一键导出 PEM 证书文件 (.crt)"
                onClick={() => onExportCert(listener)}
              >
                <Download className="size-3" />
                导出
              </Button>
            ) : null}
          </div>
        ) : (
          <div className="cell-secondary">{protocolDetail(listener)}</div>
        )}
      </TableCell>
      <TableCell className="col-bind" data-label="绑定地址">
        <div className="cell-primary mono" title={bind}>
          {bind}
        </div>
        <div className="cell-secondary">{bindTransport(listener)}</div>
      </TableCell>
      <TableCell className="col-target" data-label="回连目标">
        <div className="cell-primary mono" title={target}>
          {target}
        </div>
        <div className="cell-secondary">{targetMeta(listener)}</div>
      </TableCell>
      <TableCell className="col-status" data-label="状态">
        <span className={`ui-badge listener-status ${status.className}`}>{status.label}</span>
        <div
          className={hasError ? "cell-secondary listener-error" : "cell-secondary"}
          title={hasError ? stateDetail(listener) : undefined}
        >
          {stateDetail(listener)}
        </div>
      </TableCell>
      <TableCell className="col-params" data-label="运行参数">
        <div className="cell-primary">{runtimeMode(listener)}</div>
        <div className="cell-secondary">{runtimeMeta(listener)}</div>
      </TableCell>
      <TableCell className="col-actions" data-label="操作">
        <div className="row-actions listener-row-actions" aria-busy={busy}>
          <button
            type="button"
            className={running ? "row-action" : "row-action is-primary"}
            disabled={busy}
            onClick={() => (running ? onStop(listener.name) : onStart(listener.name))}
          >
            {running ? (pending === "stop" ? "停止中…" : "停止") : pending === "start" ? "启动中…" : "启动"}
          </button>
          {/* 编辑：打开弹窗，保存时走 listener_update（运行中的由 Core 停→换→启） */}
          <button type="button" className="row-action" disabled={busy} onClick={() => onEdit(listener)}>
            {pending === "update" ? "保存中…" : "编辑"}
          </button>
          {/* 证书：仅运行中的 HTTPS 监听器可热加载 */}
          <button
            type="button"
            className="row-action"
            disabled={certDisabled}
            title={certHint}
            onClick={() => onReloadTls(listener)}
          >
            {pending === "reload" ? "应用中…" : "证书"}
          </button>
          {/* 删除：二次确认后由页面层调用 listener_delete */}
          <button
            type="button"
            className="row-action is-danger"
            disabled={busy}
            onClick={() => onDelete(listener)}
          >
            {pending === "delete" ? "删除中…" : "删除"}
          </button>
        </div>
      </TableCell>
    </TableRow>
  );
}
