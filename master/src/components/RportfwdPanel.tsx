// 反向端口转发面板：agent 侧绑定四元组表单 + 当前转发列表。
//
// 转发真正由 agent 执行：外部连到「绑定地址:绑定端口」，
// agent 把流量转到「目标地址:目标端口」，列表读服务端账本。
import type { PortFwdRow } from "../lib/socketsApi";
import {
  RPORT_BUSY_PREFIX,
  type RelayFieldErrors,
  type RportfwdFormValues,
} from "../lib/socketRelayForm";
import { IconTrash } from "./icons";
import { RelayListShell } from "./RelayListShell";

/** 反向端口转发面板入参。 */
export interface RportfwdPanelProps {
  /** 四个网络参数当前值 */
  values: RportfwdFormValues;
  /** 单字段变化 */
  onChange: (field: keyof RportfwdFormValues, value: string) => void;
  /** 字段级错误集合 */
  errors: RelayFieldErrors;
  /** 当前转发列表 */
  rows: PortFwdRow[];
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
  /** 移除单条转发 */
  onRemove: (row: PortFwdRow) => void;
  /** 清除全部转发 */
  onClear: () => void;
  /** 重新读取列表 */
  onRefresh: () => void;
}

/** 反向端口转发表单与列表。 */
export function RportfwdPanel({
  values,
  onChange,
  errors,
  rows,
  loading,
  listError,
  busyKey,
  clearing,
  clearDisabled,
  onRemove,
  onClear,
  onRefresh,
}: RportfwdPanelProps) {
  return (
    <>
      <div className="field-row is-even">
        <div className="field">
          <label htmlFor="relayBindIp">
            绑定地址<span className="req">agent 侧</span>
          </label>
          <input
            id="relayBindIp"
            className={errors.bindIp ? "is-invalid" : undefined}
            placeholder="0.0.0.0"
            value={values.bindIp}
            onChange={(event) => onChange("bindIp", event.target.value)}
          />
          <p className={errors.bindIp ? "field-error is-visible" : "field-error"}>
            {errors.bindIp ?? ""}
          </p>
        </div>
        <div className="field">
          <label htmlFor="relayBindPort">绑定端口</label>
          <input
            id="relayBindPort"
            className={errors.bindPort ? "is-invalid" : undefined}
            inputMode="numeric"
            placeholder="8080"
            value={values.bindPort}
            onChange={(event) => onChange("bindPort", event.target.value)}
          />
          <p className={errors.bindPort ? "field-error is-visible" : "field-error"}>
            {errors.bindPort ?? ""}
          </p>
        </div>
      </div>
      <div className="field-row is-even">
        <div className="field">
          <label htmlFor="relayForwardIp">目标地址</label>
          <input
            id="relayForwardIp"
            className={errors.forwardIp ? "is-invalid" : undefined}
            placeholder="10.10.10.61"
            value={values.forwardIp}
            onChange={(event) => onChange("forwardIp", event.target.value)}
          />
          <p className={errors.forwardIp ? "field-error is-visible" : "field-error"}>
            {errors.forwardIp ?? ""}
          </p>
        </div>
        <div className="field">
          <label htmlFor="relayForwardPort">目标端口</label>
          <input
            id="relayForwardPort"
            className={errors.forwardPort ? "is-invalid" : undefined}
            inputMode="numeric"
            placeholder="22"
            value={values.forwardPort}
            onChange={(event) => onChange("forwardPort", event.target.value)}
          />
          <p className={errors.forwardPort ? "field-error is-visible" : "field-error"}>
            {errors.forwardPort ?? ""}
          </p>
        </div>
      </div>
      <p className="form-note">
        转发由 agent 执行：外部连到 agent 的「绑定地址:绑定端口」，流量会转到
        「目标地址:目标端口」。四个参数都是 IPv4 + 十进制端口。
      </p>

      <RelayListShell
        title="当前反向端口转发"
        emptyText="尚未下发反向端口转发"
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
                <th className="col-relay-main">Socket</th>
                <th>转发描述</th>
                <th className="col-relay-action">操作</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => {
                const key = `${RPORT_BUSY_PREFIX}${row.socketId}`;
                return (
                  <tr key={key}>
                    <td className="mono">{row.socketId.toString(16)}</td>
                    <td className="mono" title={row.display}>
                      {row.display}
                    </td>
                    <td className="col-relay-action">
                      <button
                        type="button"
                        className="btn btn-danger-soft relay-row-btn"
                        disabled={busyKey !== null}
                        onClick={() => onRemove(row)}
                      >
                        {busyKey === key ? (
                          "移除中…"
                        ) : (
                          <>
                            <IconTrash className="i-14" />
                            移除
                          </>
                        )}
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