// 载荷表格单行：7 列字段全部来自本机 Core 的载荷快照。
// 与首页会话行、监听器行共用 .session-row 的 44px 行高、悬停与窄屏卡片规则。
import { IconDownload, IconTrash } from "./icons";
import {
  AGENT_LABELS,
  archLabel,
  builtAtText,
  builtAtTitle,
  formatBytes,
  formatLabel,
  payloadAgentFromName,
} from "../lib/payloadFormat";
import type { ApiPayloadSummary } from "../lib/payloadTypes";
import { TableRow, TableCell } from "./ui/table";

import { Badge } from "./ui/badge";
/** 单行入参：载荷真实数据 + 下载回调。 */
export interface PayloadRowProps {
  /** 本机 Core 返回的载荷摘要 */
  payload: ApiPayloadSummary;
  /** 当前是否正在下载这一行；true 时按钮显示进度文案 */
  downloading: boolean;
  /** 当前是否正在删除这一行；true 时按钮显示进度文案 */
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
  const agentTone = agent === "specter" ? "violet" : agent === "phantom" ? "success" : agent === "archon" ? "warning" : "neutral";
  // ID 只展示前 8 位：完整 UUID 会把列撑爆，悬停时可看全量
  const shortId = payload.id.slice(0, 8);

  return (
    <TableRow className="session-row payload-row" data-agent={agentLabel} data-format={payload.format}>
      <TableCell className="col-payload" data-label="载荷">
        <div className="cell-primary mono" title={payload.name}>
          {payload.name || "未命名载荷"}
        </div>
        <div className="cell-secondary mono" title={payload.id}>
          #{shortId}
        </div>
      </TableCell>
      <TableCell className="col-agent" data-label="Agent">
        <Badge tone={agentTone}>{agentLabel}</Badge>
        <div className="cell-secondary">构建成功</div>
      </TableCell>
      <TableCell className="col-arch" data-label="架构">
        <div className="cell-primary mono">{payload.arch || "—"}</div>
        <div className="cell-secondary">{archLabel(payload.arch)}</div>
      </TableCell>
      <TableCell className="col-listener" data-label="监听器">
        <div className="cell-primary mono" title={payload.listener}>
          {payload.listener || "—"}
        </div>
      </TableCell>
      <TableCell className="col-size" data-label="大小">
        <div className="cell-primary mono">{formatBytes(payload.size_bytes)}</div>
        <div className="cell-secondary">{formatLabel(payload.format)}</div>
      </TableCell>
      <TableCell className="col-built" data-label="构建时间">
        <div className="cell-primary" title={builtAtTitle(payload.built_at)}>
          {builtAtText(payload.built_at)}
        </div>
        <div className="cell-secondary">{builtAtTitle(payload.built_at)}</div>
      </TableCell>
      <TableCell className="col-actions" data-label="操作">
        <div className="row-actions">
          <button
            type="button"
            className="row-action is-primary"
            disabled={downloading || deleting}
            onClick={() => onDownload(payload)}
          >
            <IconDownload className="i-12" />
            {downloading ? "下载中…" : "下载"}
          </button>
          <button
            type="button"
            className="row-action is-danger"
            disabled={downloading || deleting}
            onClick={() => onDelete(payload)}
          >
            <IconTrash className="i-12" />
            {deleting ? "删除中…" : "删除"}
          </button>
        </div>
      </TableCell>
    </TableRow>
  );
}
