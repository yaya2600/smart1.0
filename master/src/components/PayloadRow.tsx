// 载荷表格单行：7 列真单行（38px），去掉「构建成功 / 64位」废话，全部使用 Tailwind + shadcn Button。
import { Download, Trash2 } from "lucide-react";
import {
  AGENT_LABELS,
  builtAtText,
  builtAtTitle,
  formatBytes,
  formatLabel,
  payloadAgentFromName,
} from "../lib/payloadFormat";
import type { ApiPayloadSummary } from "../lib/payloadTypes";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import { TableRow, TableCell } from "./ui/table";

/** 单行入参：载荷真实数据 + 下载/删除回调。 */
export interface PayloadRowProps {
  /** 本机 Core 返回的载荷摘要 */
  payload: ApiPayloadSummary;
  /** 当前是否正在下载这一行 */
  downloading: boolean;
  /** 当前是否正在删除这一行 */
  deleting: boolean;
  /** 下载产物到本地 */
  onDownload: (payload: ApiPayloadSummary) => void;
  /** 打开删除确认弹窗 */
  onDelete: (payload: ApiPayloadSummary) => void;
}

/** 载荷表格单行。 */
export function PayloadRow({ payload, downloading, deleting, onDownload, onDelete }: PayloadRowProps) {
  const agent = payloadAgentFromName(payload.name);
  const agentLabel = agent === null ? "未知" : AGENT_LABELS[agent];
  const agentTone =
    agent === "specter"
      ? "violet"
      : agent === "phantom"
        ? "success"
        : agent === "archon"
          ? "warning"
          : "neutral";
  const busy = downloading || deleting;
  const formatText = formatLabel(payload.format).toUpperCase();
  const archAndFormat = [payload.arch || "—", formatText].filter(Boolean).join(" · ");

  return (
    <TableRow
      className="session-row payload-row group"
      data-agent={agentLabel}
      data-format={payload.format}
    >
      <TableCell className="col-payload" data-label="文件名">
        <span
          className="block truncate font-mono text-[13px] font-medium text-text"
          title={`${payload.name || "未命名载荷"} (#${payload.id})`}
        >
          {payload.name || "未命名载荷"}
        </span>
      </TableCell>
      <TableCell className="col-agent" data-label="Agent">
        <Badge tone={agentTone}>{agentLabel}</Badge>
      </TableCell>
      <TableCell className="col-arch" data-label="平台 · 格式">
        <span className="block truncate font-mono text-xs text-text-2" title={archAndFormat}>
          {archAndFormat}
        </span>
      </TableCell>
      <TableCell className="col-listener" data-label="监听器">
        <span className="block truncate font-mono text-xs text-text-2" title={payload.listener}>
          {payload.listener || "—"}
        </span>
      </TableCell>
      <TableCell className="col-size text-right" data-label="大小">
        <span className="font-mono text-xs tabular-nums text-text-2">
          {formatBytes(payload.size_bytes)}
        </span>
      </TableCell>
      <TableCell className="col-built text-right" data-label="构建时间">
        <span
          className="font-mono text-xs tabular-nums text-text-3"
          title={builtAtTitle(payload.built_at)}
        >
          {builtAtText(payload.built_at)}
        </span>
      </TableCell>
      <TableCell className="col-actions text-right" data-label="操作">
        <div className="inline-flex items-center justify-end gap-0.5 opacity-70 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
          <Button
            type="button"
            size="icon-sm"
            variant="ghost"
            className="size-7 text-text-2 hover:text-primary"
            disabled={busy}
            title={downloading ? "下载中…" : "下载到本地"}
            aria-label={`下载 ${payload.name}`}
            onClick={() => onDownload(payload)}
          >
            <Download className="size-3.5" />
          </Button>
          <Button
            type="button"
            size="icon-sm"
            variant="ghost"
            className="size-7 text-text-3 hover:bg-danger-soft hover:text-danger"
            disabled={busy}
            title={deleting ? "删除中…" : "删除载荷"}
            aria-label={`删除 ${payload.name}`}
            onClick={() => onDelete(payload)}
          >
            <Trash2 className="size-3.5" />
          </Button>
        </div>
      </TableCell>
    </TableRow>
  );
}
