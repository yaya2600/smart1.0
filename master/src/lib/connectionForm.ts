//! 连接表单的纯函数：规范化、校验、字段定位。
//!
//! 单独抽成模块而不是写在 Settings.tsx 里，是为了能在
//! `node --experimental-strip-types` 下直接测试，不依赖 React 与 Tauri 运行时。
import type { ServerConnection } from "./apiClient.ts";

/** 校验失败的字段名，用于把错误提示定位到对应输入框。 */
export type ConnectionField = "baseUrl" | "apiKey" | "fingerprint";

/** 证书 SHA-256 指纹：归一化后固定 64 位小写十六进制。 */
const CERT_FINGERPRINT_PATTERN = /^[0-9a-f]{64}$/;

/** 校验结果：成功时携带规范化后的配置，失败时给出中文提示与字段。 */
export type ConnectionValidation =
  | { ok: true; value: ServerConnection }
  | { ok: false; field: ConnectionField; error: string };

/** 地址示例：错误提示直接给出可对照的格式，避免用户反复试。 */
const URL_EXAMPLE = "https://127.0.0.1:50000";

/**
 * 校验并规范化连接配置。
 *
 * 规范化规则：
 * - 地址与 API Key 去掉首尾空白；
 * - 地址允许带反向代理子路径（例如 `https://host/c2`），但不允许查询串与锚点；
 * - 去掉地址结尾的所有斜杠，避免 Rust 侧拼出 `//api/v1/health`。
 */
export function validateConnection(input: ServerConnection): ConnectionValidation {
  const rawUrl = input.baseUrl.trim();
  if (!rawUrl) {
    return { ok: false, field: "baseUrl", error: "teamserver 地址不能为空" };
  }

  const scheme = /^(https?):\/\//i.exec(rawUrl);
  if (!scheme) {
    return { ok: false, field: "baseUrl", error: `地址必须以 http:// 或 https:// 开头，例如 ${URL_EXAMPLE}` };
  }

  // 只削结尾斜杠，不削协议里的 `//`：`https://` 会先被上面的长度检查拦下。
  const baseUrl = rawUrl.replace(/\/+$/, "");
  if (baseUrl.length <= scheme[1].length + 3) {
    return { ok: false, field: "baseUrl", error: `地址缺少主机名，例如 ${URL_EXAMPLE}` };
  }

  let parsed: URL;
  try {
    parsed = new URL(baseUrl);
  } catch {
    return { ok: false, field: "baseUrl", error: `地址格式不正确，例如 ${URL_EXAMPLE}` };
  }
  if (!parsed.hostname) {
    return { ok: false, field: "baseUrl", error: `地址缺少主机名，例如 ${URL_EXAMPLE}` };
  }
  if (parsed.search || parsed.hash) {
    return { ok: false, field: "baseUrl", error: "地址不能带查询参数或锚点" };
  }

  const apiKey = input.apiKey.trim();
  if (!apiKey) {
    return { ok: false, field: "apiKey", error: "API Key 不能为空" };
  }

  const rawFingerprint = input.certFingerprint?.trim() ?? "";
  const certFingerprint = rawFingerprint.replace(/[\s:]/g, "").toLowerCase();
  if (certFingerprint && !CERT_FINGERPRINT_PATTERN.test(certFingerprint)) {
    return {
      ok: false,
      field: "fingerprint",
      error: "证书指纹必须是 64 位十六进制（可包含冒号），留空则按系统 CA 校验",
    };
  }

  return { ok: true, value: { baseUrl, apiKey, certFingerprint } };
}

/**
 * 把探测结果转成界面展示的一行文案。
 *
 * 成功时附带状态码与耗时；失败时原样使用 Rust 侧给出的中文原因。
 */
export function describeProbeResult(result: {
  ok: boolean;
  status: number;
  latencyMs: number;
  message: string;
}): string {
  if (result.ok) {
    return `${result.message}（HTTP ${result.status}，${result.latencyMs} ms）`;
  }
  if (result.status === 0) {
    return result.message;
  }
  return `${result.message}（HTTP ${result.status}，${result.latencyMs} ms）`;
}