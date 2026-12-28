// 监听器字段 → 界面文案。所有取值都来自本机 Core 返回的真实配置，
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

/** 监听器状态对应的徽章色调。 */
export type ListenerStatusTone = "success" | "warning" | "danger" | "neutral";

/** 状态展示文案与徽章色调。 */
export function listenerStatus(listener: ApiListenerSummary): { label: string; tone: ListenerStatusTone } {
  switch ((listener.state?.status ?? "").toLowerCase()) {
    case "running":
      return { label: "运行中", tone: "success" };
    case "created":
      return { label: "未启动", tone: "neutral" };
    case "error":
      return { label: "异常", tone: "danger" };
    case "stopped":
      return { label: "已停止", tone: "warning" };
    default:
      return { label: "未知", tone: "neutral" };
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

/** 证书临期告警阈值（天）：剩余天数不大于该值时标黄提示。 */
export const TLS_CERT_EXPIRING_SOON_DAYS = 30;

/** 监听器列表展示的 TLS 证书徽标信息。 */
export interface ListenerTlsBadge {
  /** 证书来源文案：「自签」或「自定义」。 */
  sourceLabel: string;
  /** 剩余有效期文案（如「剩 88 天」/「已过期」）。 */
  expiryLabel: string;
  /** 视觉状态：ok=正常、warn=临期标黄、danger=过期标红。 */
  tone: "ok" | "warn" | "danger";
  /** 完整 SHA-256 指纹（大写冒号分隔）。 */
  fingerprint: string;
  /** 截断后的短指纹（前 14 位），便于行内紧凑显示。 */
  shortFingerprint: string;
  /** 悬停详述（含主题、签发者、SAN、截止日期与完整 SHA-256 指纹）。 */
  tooltip: string;
}

/** 提取 HTTPS 监听器的证书详情展示模型；非 TLS 或无证书元信息时返回 null。 */
export function tlsCertBadge(listener: ApiListenerSummary): ListenerTlsBadge | null {
  const cert = listener.tls_cert;
  if (!cert || !isListenerTls(listener)) {
    return null;
  }
  const sourceLabel = cert.source === "custom" ? "自定义" : "自签";
  const days = cert.days_remaining;
  const expired = days <= 0;
  const expiringSoon = !expired && days <= TLS_CERT_EXPIRING_SOON_DAYS;
  const tone: "ok" | "warn" | "danger" = expired ? "danger" : expiringSoon ? "warn" : "ok";
  const expiryLabel = expired ? "已过期" : `剩 ${days} 天`;
  const shortFingerprint =
    cert.sha256_fingerprint.length > 14
      ? `${cert.sha256_fingerprint.slice(0, 14)}…`
      : cert.sha256_fingerprint;
  const sansLine = cert.sans.length > 0 ? `\nSAN：${cert.sans.join(", ")}` : "";
  const tooltip = [
    `类型：${sourceLabel}证书（${cert.self_signed ? "自签" : "CA 签发"}）`,
    `主题：${cert.subject}`,
    `签发：${cert.issuer}`,
    `过期：${cert.not_after}（${expiryLabel}）`,
    `SHA-256：${cert.sha256_fingerprint}`,
  ].join("\n") + sansLine;

  return {
    sourceLabel,
    expiryLabel,
    tone,
    fingerprint: cert.sha256_fingerprint,
    shortFingerprint,
    tooltip,
  };
}

/** 暴露方式文案：直连或经重定向器。 */
export function exposureLabel(listener: ApiListenerSummary): string {
  if (listener.protocol.toLowerCase() !== "http") {
    return "监听器";
  }
  return runtimeConfig(listener).behind_redirector ? "经重定向器" : "直连暴露";
}

/** 把 IPv6 字面量包成方括号，避免 `::1:19100` 这类歧义展示。 */
function formatHostForDisplay(host: string): string {
  const trimmed = host.trim();
  if (trimmed.startsWith("[") && trimmed.endsWith("]")) return trimmed;
  return trimmed.includes(":") ? `[${trimmed}]` : trimmed;
}

/** 绑定地址：host_bind:port_bind（IPv6 自动补方括号）。 */
export function bindAddress(listener: ApiListenerSummary): string {
  const config = runtimeConfig(listener);
  if (config.host_bind && typeof config.port_bind === "number") {
    return `${formatHostForDisplay(config.host_bind)}:${config.port_bind}`;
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

/** 运行参数主文案：HTTP/HTTPS 统一使用标准 ECDH 加密模式。 */
export function runtimeMode(listener: ApiListenerSummary): string {
  if (listener.protocol.toLowerCase() !== "http") {
    return "--";
  }
  return "标准模式";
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
