//! 传输历史区块：表格 + 分页 + 清空。
//!
//! 记录只保留终态（成功 / 失败），所以行样式也只有这两种；
//! v1 的「进行中」行随轮询一起删掉了，进行中的进度在各栏上方的进度条里。

import { Pager } from "../../components/Pager.tsx";
import { formatBytes } from "../../lib/payloadFormat.ts";
import { TRANSFER_COLUMN_COUNT, formatHistoryTime, transferStatusLabel } from "./format.ts";
import type { FileTransferHistoryState } from "./useTransferHistory.ts";

/** 历史区块入参：整份历史状态。 */
export interface TransferHistoryProps {
  /** 记录、加载态、分页与清空动作。 */
  history: FileTransferHistoryState;
}

/** 传输历史表格。 */
export function TransferHistory({ history }: TransferHistoryProps) {
  const { records, loading, pager, clear } = history;

  return (
    <section className="transfer-history" aria-label="传输历史">
      <header className="transfer-history-head">
        <h3>传输历史</h3>
        <span className="transfer-history-count">
          {loading ? "读取中…" : `共 ${records.length} 条`}
        </span>
        <button type="button" className="btn btn-ghost" onClick={clear} disabled={records.length === 0}>
          清空
        </button>
      </header>
      <div className="transfer-table-wrap">
        <table className="transfer-table">
          <thead>
            <tr>
              <th className="col-at">时间</th>
              <th className="col-direction">方向</th>
              <th className="col-local">本地路径</th>
              <th className="col-remote">远端路径</th>
              <th className="col-size">已传 / 总量</th>
              <th className="col-status">状态</th>
              <th className="col-note">说明</th>
            </tr>
          </thead>
          <tbody>
            {loading && records.length === 0 ? (
              <tr className="transfer-empty-row">
                <td colSpan={TRANSFER_COLUMN_COUNT}>
                  <span className="task-spinner" aria-hidden="true" /> 正在读取传输历史…
                </td>
              </tr>
            ) : records.length === 0 ? (
              <tr className="transfer-empty-row">
                <td colSpan={TRANSFER_COLUMN_COUNT}>暂无传输记录</td>
              </tr>
            ) : (
              pager.slice.map((record) => (
                <tr
                  key={record.id}
                  className={record.status === "failed" ? "is-failed" : "is-success"}
                >
                  <td className="col-at mono">{formatHistoryTime(record.at)}</td>
                  <td className="col-direction">
                    <span className={`transfer-direction is-${record.direction}`}>
                      {record.direction === "upload" ? "上传" : "下载"}
                    </span>
                  </td>
                  <td className="col-local mono" title={record.localPath}>
                    {record.localPath || "—"}
                  </td>
                  <td className="col-remote mono" title={record.remotePath}>
                    {record.remotePath || "—"}
                  </td>
                  <td className="col-size mono">{formatBytes(record.sizeBytes)}</td>
                  <td className="col-status">
                    <span className={`transfer-status is-${record.status}`}>
                      {transferStatusLabel(record.status)}
                    </span>
                  </td>
                  <td className="col-note" title={record.error ?? ""}>
                    {record.error ?? "—"}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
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
    </section>
  );
}