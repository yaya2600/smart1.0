// 监听器表格单行：6 列真单行（38px），状态用 6px 圆点 + 文案，低频操作收进 shadcn ActionMenu。
//
// 行内写操作对应 Tauri command：
// - 启动 / 停止 → listener_toggle
// - 编辑        → listener_update
// - 证书        → listener_reload_tls（运行中 HTTPS）
// - 删除        → listener_delete
import { Copy, Download, MoreHorizontal, Pencil, ShieldCheck, Trash2 } from "lucide-react";
import {
  bindAddress,
  exposureLabel,
  isListenerRunning,
  isListenerTls,
  listenerStatus,
  protocolLabel,
  runtimeMeta,
  runtimeMode,
  stateDetail,
  targetAddress,
  tlsCertBadge,
} from "../lib/listenerFormat";
import type { ListenerActionKind } from "../lib/listenerActions";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { cn } from "../lib/utils";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import { TableRow, TableCell } from "./ui/table";
import { ActionMenu, type ActionMenuItem } from "./ui/toolbar";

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

/** 监听器状态 → 6px 圆点与文案色调。 */
function statusDotClass(tone: ReturnType<typeof listenerStatus>["tone"]): string {
  switch (tone) {
    case "success":
      return "bg-success";
    case "danger":
      return "bg-danger";
    case "warning":
      return "bg-warning";
    default:
      return "bg-text-3/60";
  }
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
  const hasError = Boolean(listener.state?.last_error?.trim());
  const target = targetAddress(listener);
  const bind = bindAddress(listener);
  const running = isListenerRunning(listener);
  const busy = pending !== undefined;
  const tls = isListenerTls(listener);
  const certBadge = tlsCertBadge(listener);
  const certDisabled = busy || !running || !tls;

  const certToneClass =
    certBadge?.tone === "danger"
      ? "text-danger font-medium"
      : certBadge?.tone === "warn"
        ? "text-warning font-medium"
        : "text-text-3";

  const menuItems: ActionMenuItem[] = [
    {
      id: "edit",
      label: pending === "update" ? "保存中…" : "编辑配置",
      icon: <Pencil className="size-3.5" />,
      disabled: busy,
      onSelect: () => onEdit(listener),
    },
    {
      id: "reload-tls",
      label: pending === "reload" ? "应用中…" : "热加载 TLS 证书",
      icon: <ShieldCheck className="size-3.5" />,
      disabled: certDisabled,
      hidden: !tls,
      onSelect: () => onReloadTls(listener),
    },
    {
      id: "copy-fp",
      label: "复制证书指纹",
      icon: <Copy className="size-3.5" />,
      hidden: !certBadge || !onCopyFingerprint,
      onSelect: () => certBadge && onCopyFingerprint?.(listener, certBadge.fingerprint),
    },
    {
      id: "export-cert",
      label: "导出 PEM 证书",
      icon: <Download className="size-3.5" />,
      hidden: !certBadge || !onExportCert,
      onSelect: () => onExportCert?.(listener),
    },
    {
      id: "delete",
      label: pending === "delete" ? "删除中…" : "删除监听器",
      icon: <Trash2 className="size-3.5" />,
      tone: "danger",
      disabled: busy,
      onSelect: () => onDelete(listener),
    },
  ];

  const targetTitle = `${target}\n运行参数：${runtimeMode(listener)} · ${runtimeMeta(listener)}`;

  return (
    <TableRow
      className="session-row listener-row"
      data-protocol={listener.protocol}
      data-status={listener.state?.status ?? ""}
    >
      {/* 1. 名称 */}
      <TableCell className="col-name" data-label="名称">
        <span
          className="block truncate text-[13px] font-medium text-text"
          title={`${listener.name} · ${exposureLabel(listener)}`}
        >
          {listener.name}
        </span>
      </TableCell>

      {/* 2. 协议 / TLS */}
      <TableCell className="col-proto" data-label="协议 / TLS">
        <div className="flex items-center gap-1.5 min-w-0" title={certBadge?.tooltip}>
          <Badge tone={tls ? "info" : "neutral"} className="font-mono shrink-0">
            {protocolLabel(listener.protocol)}
          </Badge>
          {certBadge ? (
            <span className={cn("truncate text-[11px]", certToneClass)}>
              {certBadge.expiryLabel}
            </span>
          ) : null}
        </div>
      </TableCell>

      {/* 3. 监听地址 */}
      <TableCell className="col-bind" data-label="监听地址">
        <span className="block truncate font-mono text-xs text-text-2" title={bind}>
          {bind}
        </span>
      </TableCell>

      {/* 4. 回连目标 */}
      <TableCell className="col-target" data-label="回连目标">
        <span className="block truncate font-mono text-xs text-text-2" title={targetTitle}>
          {target}
        </span>
      </TableCell>

      {/* 5. 状态 */}
      <TableCell className="col-status" data-label="状态">
        <div
          className="flex items-center gap-1.5 min-w-0"
          title={stateDetail(listener)}
        >
          <span className={cn("size-[6px] shrink-0 rounded-full", statusDotClass(status.tone))} aria-hidden="true" />
          <span className={cn("truncate text-xs", hasError ? "text-danger font-medium" : "text-text-2")}>
            {status.label}
          </span>
        </div>
      </TableCell>

      {/* 6. 操作：单按钮启停 + ActionMenu 收纳编辑/证书/删除 */}
      <TableCell className="col-actions text-right" data-label="操作">
        <div className="inline-flex items-center justify-end gap-1" aria-busy={busy}>
          <Button
            type="button"
            size="sm"
            variant={running ? "soft" : "primary"}
            className="h-7 px-2.5 text-xs"
            disabled={busy}
            onClick={() => (running ? onStop(listener.name) : onStart(listener.name))}
          >
            {running ? (pending === "stop" ? "停止中…" : "停止") : pending === "start" ? "启动中…" : "启动"}
          </Button>
          <ActionMenu
            icon={<MoreHorizontal className="size-3.5" />}
            hideChevron
            align="right"
            size="icon-sm"
            variant="ghost"
            className="size-7 border-transparent text-text-3 hover:border-line hover:text-text"
            ariaLabel={`监听器 ${listener.name} 更多操作`}
            title="更多操作"
            disabled={busy}
            items={menuItems}
          />
        </div>
      </TableCell>
    </TableRow>
  );
}
