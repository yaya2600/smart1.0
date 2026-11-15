// 监听器字段 → 界面文案。所有取值都来自 teamserver 返回的真实配置，
// 不在这里编造默认监听器或演示数据。
import type { ApiListenerRuntimeConfig, ApiListenerSummary } from "./listenerTypes";

/** 取出内层运行配置；缺失时返回空对象，调用方无需重复判空。 */
function runtimeConfig(listener: ApiListenerSummary): ApiListenerRuntimeConfig {
  return listener.config?.config ?? {};
}

/** 是否运行中（大小写不敏感，兼容服务端枚举序列化差异）。 */
export function isListenerRunning(listener: ApiListenerSummary): boolean {
  return (listener.state?.status ?? "").toLowerCase() === "running";
}

/**
 * 是否为 HTTPS（TLS）监听器。
 *
 * 只看配置里的 secure 标记：证书热加载命令 listener_reload_tls 只对
 * 运行中的 HTTPS 监听器开放，明文 HTTP 监听器提交证书会被 Core 拒绝。
 */
export function isListenerTls(listener: ApiListenerSummary): boolean {
  return listener.protocol.toLowerCase() === "http" && runtimeConfig(listener).secure === true;
}

/** 状态展示文案与样式类。 */
export function listenerStatus(listener: ApiListenerSummary): { label: string; className: string } {
  switch ((listener.state?.status ?? "").toLowerCase()) {
    case "running":
      return { label: "运行中", className: "is-running" };
    case "created":
      return { label: "未启动", className: "is-created" };
    case "error":
      return { label: "异常", className: "is-error" };
    case "stopped":
      return { label: "已停止", className: "is-stopped" };
    default:
      return { label: "未知", className: "is-created" };
  }
}

/** 协议展示文案。 */
export function protocolLabel(protocol: string): string {
  return protocol ? protocol.toUpperCase() : "--";
}

/** 协议样式类：当前只有 http，保留样式钩子便于后续扩展。 */
export function protocolClass(protocol: string): string {
  return protocol.toLowerCase() === "http" ? "is-http" : "";
}

/** 协议副文案：HTTP 区分 TLS/明文。 */
export function protocolDetail(listener: ApiListenerSummary): string {
  if (listener.protocol.toLowerCase() !== "http") {
    return "--";
  }
  return runtimeConfig(listener).secure ? "TLS" : "明文";
}

/** 暴露方式文案：直连或经重定向器。 */
export function exposureLabel(listener: ApiListenerSummary): string {
  if (listener.protocol.toLowerCase() !== "http") {
    return "监听器";
  }
  return runtimeConfig(listener).behind_redirector ? "经重定向器" : "直连暴露";
}

/** 绑定地址：host_bind:port_bind。 */
export function bindAddress(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  if (config.host_bind && typeof config.port_bind === "number") {
    return `${config.host_bind}:${config.port_bind}`;
  }
  return "--";
}

/** 绑定地址的传输层说明。 */
export function bindTransport(listener: ApiListenerSummary): string {
  return listener.protocol.toLowerCase() === "http" ? "TCP" : "--";
}

/** 回连目标：HTTP 取 hosts。 */
export function targetAddress(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  if (Array.isArray(config.hosts) && config.hosts.length > 0) {
    return config.hosts.join("、");
  }
  return "--";
}

/** 主机轮询策略文案。 */
function rotationLabel(value: string): string {
  switch (value.toLowerCase()) {
    case "round-robin":
      return "轮询";
    case "random":
      return "随机";
    case "failover":
      return "故障转移";
    default:
      return value;
  }
}

/** 回连目标的附加说明：轮询策略 / TLS。 */
export function targetMeta(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  if (config.host_rotation) {
    return rotationLabel(config.host_rotation);
  }
  if (config.secure) {
    return "TLS";
  }
  return "--";
}

/** 运行参数主文案：HTTP 标准 / 兼容模式。 */
export function runtimeMode(listener: ApiListenerSummary): string {
  if (listener.protocol.toLowerCase() !== "http") {
    return "--";
  }
  return runtimeConfig(listener).legacy_mode ? "兼容模式" : "标准模式";
}

/** 运行参数附加文案：HTTP URI 数。 */
export function runtimeMeta(listener: ApiListenerSummary): string {
  if (listener.protocol.toLowerCase() !== "http") {
    return "--";
  }
  const config = runtimeConfig(listener);
  return `${Array.isArray(config.uris) ? config.uris.length : 0} 条 URI`;
}

/** 状态副文案：优先展示真实错误，其次给出正常说明。 */
export function stateDetail(listener: ApiListenerSummary): string {
  const error = listener.state?.last_error;
  return error && error.trim() ? error.trim() : "无错误";
}

/** 毫秒时间戳 → 本地 HH:MM:SS；null 显示 --:--:--。 */
export function formatClock(timestamp: number | null): string {
  if (timestamp === null) {
    return "--:--:--";
  }
  const date = new Date(timestamp);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}