// SOCKS5 面板：监听地址 / 端口表单 + 当前监听器列表。
//
// SOCKS5 监听器由 master 进程自己绑定，默认 127.0.0.1，也可显式填 0.0.0.0
// 对外开放；新增 / 关闭即时生效，因此这里只收集参数、展示服务端账本，
// 不做任何网络连接。
import { SOCKS_BIND_HINT, type SocksServerRow } from "../lib/socketsApi";
import { Input } from "./ui/input";
import { Button } from "./ui/button";
import { SOCKS_BUSY_PREFIX } from "../lib/socketRelayForm";
import { RelayListShell } from "./RelayListShell";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./ui/table";

/** SOCKS5 面板入参。 */
export interface SocksRelayPanelProps {
  /** 监听地址输入框当前值 */
  bindAddr: string;
  /** 监听地址输入变化 */
  onBindAddrChange: (value: string) => void;
  /** 监听地址字段错误文案 */
  bindAddrError?: string;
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
  bindAddr,
  onBindAddrChange,
  bindAddrError,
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
        <label htmlFor="relaySocksBind">监听地址</label>
        <Input
          id="relaySocksBind"
          className={bindAddrError ? "is-invalid" : undefined}
          placeholder="127.0.0.1"
          value={bindAddr}
          onChange={(event) => onBindAddrChange(event.target.value)}
        />
        <p className={bindAddrError ? "field-error is-visible" : "field-error"}>{bindAddrError ?? ""}</p>
      </div>
      <div className="field">
        <label htmlFor="relaySocksPort">本地端口</label>
        <Input
          id="relaySocksPort"
          className={portError ? "is-invalid" : undefined}
          inputMode="numeric"
          placeholder="1080"
          value={port}
          onChange={(event) => onPortChange(event.target.value)}
        />
        <p className={portError ? "field-error is-visible" : "field-error"}>{portError ?? ""}</p>
      </div>
      <p className="form-note">{SOCKS_BIND_HINT}</p>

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
          <Table className="task-table relay-table">
            <TableHeader>
              <TableRow>
                <TableHead className="col-relay-main">端口</TableHead>
                <TableHead>监听地址</TableHead>
                <TableHead className="col-relay-action">操作</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {rows.map((row) => {
                const key = `${SOCKS_BUSY_PREFIX}${row.port}`;
                return (
                  <TableRow key={key}>
                    <TableCell className="mono">{row.port}</TableCell>
                    <TableCell className="mono">{row.localAddr}</TableCell>
                    <TableCell className="col-relay-action">
                      <Button
                        variant="danger-soft"
                        className="relay-row-btn"
                        type="button"
                        disabled={busyKey !== null}
                        onClick={() => onKill(row)}
                      >
                        {busyKey === key ? "关闭中…" : "关闭"}
                      </Button>
                    </TableCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        </div>
      </RelayListShell>
    </>
  );
}
