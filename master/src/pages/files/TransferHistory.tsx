//! 传输历史区块：表格 + 分页 + 清空。
//!
//! 记录只保留终态（成功 / 失败），所以行样式也只有这两种；
//! v1 的「进行中」行随轮询一起删掉了，进行中的进度在各栏上方的进度条里。

import { Pager } from "../../components/Pager.tsx";
import { Button } from "../../components/ui/button";
import { formatBytes } from "../../lib/payloadFormat.ts";
import { TRANSFER_COLUMN_COUNT, formatHistoryTime, transferStatusLabel } from "./format.ts";
import type { FileTransferHistoryState } from "./useTransferHistory.ts";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "../../components/ui/table";

import { Card } from "../../components/ui/card";
import { Badge } from "../../components/ui/badge";
/** 历史区块入参：整份历史状态。 */
export interface TransferHistoryProps {
  /** 记录、加载态、分页与清空动作。 */
  history: FileTransferHistoryState;
}

/** 传输历史表格。 */
export function TransferHistory({ history }: TransferHistoryProps) {
  const { records, loading, pager, clear } = history;

  return (
    <Card as="section" className="transfer-history" aria-label="传输历史">
      <header className="transfer-history-head">
        <h3>传输历史</h3>
        <span className="transfer-history-count">{loading ? "读取中…" : `共 ${records.length} 条`}</span>
        <Button variant="ghost" type="button" onClick={clear} disabled={records.length === 0}>
          清空
        </Button>
      </header>
      <div className="transfer-table-wrap">
        <Table className="transfer-table">
          <TableHeader>
            <TableRow>
              <TableHead className="col-at">时间</TableHead>
              <TableHead className="col-direction">方向</TableHead>
              <TableHead className="col-local">本地路径</TableHead>
              <TableHead className="col-remote">远端路径</TableHead>
              <TableHead className="col-size">已传 / 总量</TableHead>
              <TableHead className="col-status">状态</TableHead>
              <TableHead className="col-note">说明</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {loading && records.length === 0 ? (
              <TableRow className="transfer-empty-row">
                <TableCell colSpan={TRANSFER_COLUMN_COUNT}>
                  <span className="task-spinner" aria-hidden="true" /> 正在读取传输历史…
                </TableCell>
              </TableRow>
            ) : records.length === 0 ? (
              <TableRow className="transfer-empty-row">
                <TableCell colSpan={TRANSFER_COLUMN_COUNT}>暂无传输记录</TableCell>
              </TableRow>
            ) : (
              pager.slice.map((record) => (
                <TableRow key={record.id} className={record.status === "failed" ? "is-failed" : "is-success"}>
                  <TableCell className="col-at mono">{formatHistoryTime(record.at)}</TableCell>
                  <TableCell className="col-direction">
                    <Badge tone={record.direction === "upload" ? "info" : "warning"}>
                      {record.direction === "upload" ? "上传" : "下载"}
                    </Badge>
                  </TableCell>
                  <TableCell className="col-local mono" title={record.localPath}>
                    {record.localPath || "—"}
                  </TableCell>
                  <TableCell className="col-remote mono" title={record.remotePath}>
                    {record.remotePath || "—"}
                  </TableCell>
                  <TableCell className="col-size mono">{formatBytes(record.sizeBytes)}</TableCell>
                  <TableCell className="col-status">
                    <Badge tone={record.status === "failed" ? "danger" : "success"}>
                      {transferStatusLabel(record.status)}
                    </Badge>
                  </TableCell>
                  <TableCell className="col-note" title={record.error ?? ""}>
                    {record.error ?? "—"}
                  </TableCell>
                </TableRow>
              ))
            )}
          </TableBody>
        </Table>
      </div>
      <div className="transfer-history-foot">
        <Pager
          total={records.length}
          limit={pager.limit}
          offset={pager.offset}
          disabled={loading}
          onOffsetChange={pager.setOffset}
          onLimitChange={pager.setLimit}
        />
      </div>
    </Card>
  );
}
