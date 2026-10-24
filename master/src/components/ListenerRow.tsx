// 监听器表格单行：7 列字段全部来自 teamserver `/api/v1/listeners`。
// 与首页会话行共用 .session-row 的行高、悬停、窄屏卡片规则，保证两页视觉一致。
import {
  bindAddress,
  bindTransport,
  exposureLabel,
  isListenerRunning,
  listenerStatus,
  protocolClass,
  protocolDetail,
  protocolLabel,
  runtimeMeta,
  runtimeMode,
  stateDetail,
  targetAddress,
  targetMeta,
} from "../lib/listenerFormat";
import type { ListenerActionKind } from "../lib/listenerActions";
import type { ApiListenerSummary } from "../lib/listenerTypes";

/** 单行入参：监听器真实数据 + 行内写操作回调。 */
export interface ListenerRowProps {
  /** teamserver 返回的监听器摘要 */
  listener: ApiListenerSummary;
  /** 当前行正在执行的写操作；undefined 表示空闲 */
  pending?: ListenerActionKind;
  /** 启动监听器 */
  onStart: (name: string) => void;
  /** 停止监听器 */
  onStop: (name: string) => void;
  /** 打开编辑弹窗 */
  onEdit: (name: string) => void;
  /** 打开证书热加载弹窗 */
  onTls: (name: string) => void;
  /** 打开删除确认弹窗 */
  onDelete: (name: string) => void;
}

/** 行内按钮的禁用提示：只有运行中的 HTTPS 监听器能热加载证书。 */
const TLS_DISABLED_HINT = "仅运行中的 HTTPS 监听器支持热加载";

export function ListenerRow({
  listener,
  pending,
  onStart,
  onStop,
  onEdit,
  onTls,
  onDelete,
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
  // 证书热加载的前置条件：HTTP 协议 + secure=true + 正在运行
  const canReloadTls =
    listener.protocol === "http" && listener.config?.config?.secure === true && running;

  return (
    <tr
      className="session-row listener-row"
      data-protocol={listener.protocol}
      data-status={listener.state?.status ?? ""}
    >
      <td className="col-name" data-label="监听器">
        <div className="cell-primary">{listener.name}</div>
        <div className="cell-secondary">{exposureLabel(listener)}</div>
      </td>
      <td className="col-proto" data-label="协议">
        <span className={`listener-proto ${protocolClass(listener.protocol)}`}>
          {protocolLabel(listener.protocol)}
        </span>
        <div className="cell-secondary">{protocolDetail(listener)}</div>
      </td>
      <td className="col-bind" data-label="绑定地址">
        <div className="cell-primary mono" title={bind}>{bind}</div>
        <div className="cell-secondary">{bindTransport(listener)}</div>
      </td>
      <td className="col-target" data-label="回连目标">
        <div className="cell-primary mono" title={target}>{target}</div>
        <div className="cell-secondary">{targetMeta(listener)}</div>
      </td>
      <td className="col-status" data-label="状态">
        <span className={`listener-status ${status.className}`}>{status.label}</span>
        <div
          className={hasError ? "cell-secondary listener-error" : "cell-secondary"}
          title={hasError ? stateDetail(listener) : undefined}
        >
          {stateDetail(listener)}
        </div>
      </td>
      <td className="col-params" data-label="运行参数">
        <div className="cell-primary">{runtimeMode(listener)}</div>
        <div className="cell-secondary">{runtimeMeta(listener)}</div>
      </td>
      <td className="col-actions" data-label="操作">
        <div className="row-actions listener-row-actions" aria-busy={busy}>
          <button
            type="button"
            className={running ? "row-action" : "row-action is-primary"}
            disabled={busy}
            onClick={() => (running ? onStop(listener.name) : onStart(listener.name))}
          >
            {running
              ? pending === "stop"
                ? "停止中…"
                : "停止"
              : pending === "start"
                ? "启动中…"
                : "启动"}
          </button>
          <button
            type="button"
            className="row-action"
            disabled={busy}
            onClick={() => onEdit(listener.name)}
          >
            {pending === "edit" ? "保存中…" : "编辑"}
          </button>
          <button
            type="button"
            className="row-action"
            disabled={busy || !canReloadTls}
            title={canReloadTls ? "热加载服务器证书" : TLS_DISABLED_HINT}
            onClick={() => onTls(listener.name)}
          >
            {pending === "tls" ? "应用中…" : "证书"}
          </button>
          <button
            type="button"
            className="row-action is-danger"
            disabled={busy}
            onClick={() => onDelete(listener.name)}
          >
            {pending === "delete" ? "删除中…" : "删除"}
          </button>
        </div>
      </td>
    </tr>
  );
}