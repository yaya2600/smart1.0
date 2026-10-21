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

/** 协议样式类：http / smb / dns / external。 */
export function protocolClass(protocol: string): string {
  const value = protocol.toLowerCase();
  return value === "smb" || value === "dns" || value === "external" ? `is-${value}` : "";
}

/** 协议副文案：HTTP 区分 TLS/明文，其他协议标注传输形态。 */
export function protocolDetail(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  switch (listener.protocol.toLowerCase()) {
    case "http":
      return config.secure ? "TLS" : "明文";
    case "smb":
      return "管道";
    case "dns":
      return "DNS";
    case "external":
      return "外部";
    default:
      return "--";
  }
}

/** 暴露方式文案：区分直连、重定向器后、DNS 隧道、SMB 管道、外部服务。 */
export function exposureLabel(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  switch (listener.protocol.toLowerCase()) {
    case "http":
      return config.behind_redirector ? "经重定向器" : "直连暴露";
    case "dns":
      return "DNS 隧道";
    case "smb":
      return "SMB 管道";
    case "external":
      return "外部服务";
    default:
      return "监听器";
  }
}

/** 绑定地址：HTTP/DNS 为 host_bind:port_bind，SMB 为管道，External 为端点。 */
export function bindAddress(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  const protocol = listener.protocol.toLowerCase();
  if (protocol === "smb" && config.pipe_name) {
    return `\\\\.\\pipe\\${config.pipe_name}`;
  }
  if (protocol === "external" && config.endpoint) {
    return config.endpoint;
  }
  if (config.host_bind && typeof config.port_bind === "number") {
    return `${config.host_bind}:${config.port_bind}`;
  }
  if (config.domain) {
    return config.domain;
  }
  return "--";
}

/** 绑定地址的传输层说明。 */
export function bindTransport(listener: ApiListenerSummary): string {
  switch (listener.protocol.toLowerCase()) {
    case "dns":
      return "UDP";
    case "smb":
      return "命名管道";
    case "external":
      return "外部服务";
    default:
      return "TCP";
  }
}

/** 回连目标：HTTP 取 hosts，DNS 取 domain，SMB 取管道名，External 取 endpoint。 */
export function targetAddress(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  if (Array.isArray(config.hosts) && config.hosts.length > 0) {
    return config.hosts.join("、");
  }
  if (config.domain) {
    return config.domain;
  }
  if (config.endpoint) {
    return config.endpoint;
  }
  if (config.pipe_name) {
    return config.pipe_name;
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

/** 回连目标的附加说明：轮询策略 / DNS 记录类型 / TLS。 */
export function targetMeta(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  if (config.host_rotation) {
    return rotationLabel(config.host_rotation);
  }
  if (Array.isArray(config.record_types) && config.record_types.length > 0) {
    return config.record_types.join(" / ");
  }
  if (config.secure) {
    return "TLS";
  }
  return "--";
}

/** 运行参数主文案：HTTP 模式 / DNS 记录数 / SMB 管道 / External 桥接。 */
export function runtimeMode(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  switch (listener.protocol.toLowerCase()) {
    case "http":
      return config.legacy_mode ? "兼容模式" : "标准模式";
    case "dns":
      return `${Array.isArray(config.record_types) ? config.record_types.length : 0} 种记录`;
    case "smb":
      return "命名管道";
    case "external":
      return "服务桥接";
    default:
      return "--";
  }
}

/** 运行参数附加文案：HTTP URI 数 / DNS 域名 / 其他协议端点。 */
export function runtimeMeta(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  switch (listener.protocol.toLowerCase()) {
    case "http":
      return `${Array.isArray(config.uris) ? config.uris.length : 0} 条 URI`;
    case "dns":
      return config.domain ?? "--";
    case "smb":
      return config.pipe_name ?? "--";
    case "external":
      return config.endpoint ?? "--";
    default:
      return "--";
  }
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