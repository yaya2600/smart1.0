// SOCKS5 面板：本地监听端口表单 + 当前监听器列表。
//
// SOCKS5 监听器由 master 进程绑定在 127.0.0.1，新增 / 关闭即时生效，
// 因此这里只负责收集端口、展示服务端账本，不做任何网络连接。
import type { SocksServerRow } from "../lib/socketsApi";
import { SOCKS_BUSY_PREFIX } from "../lib/socketRelayForm";
import { RelayListShell } from "./RelayListShell";

/** SOCKS5 面板入参。 */
export interface SocksRelayPanelProps {
  /** 端口输入框当前值 */
  port: string;
  /** 端口输入变化 */
  onPortChange: (value: string) => void;
  /** 端口字段错误文案 */
  portError?: string;
  /** 当前监听器列表 */
  rows: SocksServerRow[];
  /** 列表是否加载中 */
  loading: boolean;
  /** 列表加载错误；null 表示正常 */
  listError: string | null;
  /** 行内操作忙碌键；null 表示空闲 */
  busyKey: string | null;
  /** 「全部关闭」是否正在执行 */
  clearing: boolean;
  /** 「全部关闭」是否禁用 */
  clearDisabled: boolean;
  /** 关闭单个监听器 */
  onKill: (row: SocksServerRow) => void;
  /** 关闭全部监听器 */
  onClear: () => void;
  /** 重新读取列表 */
  onRefresh: () => void;
}

/** SOCKS5 表单与监听器列表。 */
export function SocksRelayPanel({
  port,
  onPortChange,
  portError,
  rows,
  loading,
  listError,
  busyKey,
  clearing,
  clearDisabled,
  onKill,
  onClear,
  onRefresh,
}: SocksRelayPanelProps) {
  return (
    <>
      <div className="field">
        <label htmlFor="relaySocksPort">本地端口</label>
        <input
          id="relaySocksPort"
          className={portError ? "is-invalid" : undefined}
          inputMode="numeric"
          placeholder="1080"
          value={port}
          onChange={(event) => onPortChange(event.target.value)}
        />
        <p className={portError ? "field-error is-visible" : "field-error"}>
          {portError ?? ""}
        </p>
      </div>
      <p className="form-note">
        监听地址固定为 127.0.0.1，只有 master 本机能连；浏览器 / 工具把 SOCKS5
        代理指向该端口即可走到目标内网。
      </p>

      <RelayListShell
        title="当前 SOCKS5 监听"
        emptyText="尚未启动 SOCKS5 监听器"
        count={rows.length}
        clearing={clearing}
        clearDisabled={clearDisabled}
        onClear={onClear}
        loading={loading}
        listError={listError}
        onRefresh={onRefresh}
      >
        <div className="task-table-wrap relay-table-wrap">
          <table className="task-table relay-table">
            <thead>
              <tr>
                <th className="col-relay-main">端口</th>
                <th>监听地址</th>
                <th className="col-relay-action">操作</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => {
                const key = `${SOCKS_BUSY_PREFIX}${row.port}`;
                return (
                  <tr key={key}>
                    <td className="mono">{row.port}</td>
                    <td className="mono">{row.localAddr}</td>
                    <td className="col-relay-action">
                      <button
                        type="button"
                        className="btn btn-danger-soft relay-row-btn"
                        disabled={busyKey !== null}
                        onClick={() => onKill(row)}
                      >
                        {busyKey === key ? "关闭中…" : "关闭"}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </RelayListShell>
    </>
  );
}