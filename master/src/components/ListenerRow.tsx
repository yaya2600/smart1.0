// 监听器表格单行：6 列字段全部来自 teamserver `/api/v1/listeners`。
// 与首页会话行共用 .session-row 的行高、悬停、窄屏卡片规则，保证两页视觉一致。
import {
  bindAddress,
  bindTransport,
  exposureLabel,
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
import type { ApiListenerSummary } from "../lib/listenerTypes";

export function ListenerRow({ listener }: { listener: ApiListenerSummary }) {
  const status = listenerStatus(listener);
  // 真实错误单独着色；无错误时保持普通辅助文本
  const hasError = Boolean(listener.state?.last_error?.trim());
  const target = targetAddress(listener);
  const bind = bindAddress(listener);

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
    </tr>
  );
}