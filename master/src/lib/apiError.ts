// 通用 HTTP 错误解析：把 Rust 代理层返回的错误文本还原成状态码 + teamserver 错误码。
//
// Rust 侧 `api_get` / `api_request` 的失败格式固定为：
//   `{url} returned HTTP {status}: {body}`
// body 通常是 teamserver 的 `{"error":{"code":"...","message":"..."}}`。
// 解析失败时保留原文，避免把证书错误或网络错误吞成一句“操作失败”。

/** 解析后的错误详情。 */
export interface ApiErrorDetail {
  /** HTTP 状态码；网络层失败为 null */
  status: number | null;
  /** teamserver 稳定错误码；无法解析为 null */
  code: string | null;
  /** 服务端原文或网络错误文本 */
  message: string;
}

/**
 * 解析 Rust 代理错误。
 *
 * @param error 任意抛出值；字符串、Error 均可
 * @returns 状态码、错误码与可读原文
 */
export function parseHttpError(error: unknown): ApiErrorDetail {
  const raw = error instanceof Error ? error.message : String(error);
  const match = /returned HTTP (\d+): ([\s\S]*)$/.exec(raw);
  const status = match ? Number(match[1]) : null;
  const bodyText = match ? match[2] : raw;

  try {
    const parsed = JSON.parse(bodyText) as {
      error?: { code?: unknown; message?: unknown };
    };
    const code = typeof parsed.error?.code === "string" ? parsed.error.code : null;
    const message =
      typeof parsed.error?.message === "string" ? parsed.error.message : bodyText;
    return { status, code, message };
  } catch {
    return { status, code: null, message: raw };
  }
}

/**
 * 常见 HTTP 状态码 → 中文提示。
 *
 * @param status 状态码；null 表示请求没走到 HTTP 层
 * @returns 对应文案；无需特殊处理时返回 null
 */
export function httpStatusMessage(status: number | null): string | null {
  if (status === 401) {
    return "API Key 无效或已过期，请检查连接配置";
  }
  if (status === 403) {
    return "当前 API Key 角色无权执行该操作";
  }
  if (status === 429) {
    return "请求过于频繁，请稍后重试";
  }
  return null;
}