// 通用命令错误解析：把 Tauri command 抛出的错误还原成“错误码 + 可读原文”。
//
// v2 单进程版没有 HTTP 层，Rust 侧 `to_command_error` 直接把 `ToolError`
// 的 Display 交给前端，形如 `NOT_FOUND: agent 0012AB34 不存在`、
// `INVALID_ARGS: 缺少 agentId`。
// 解析失败时保留原文，避免把证书错误或网络错误吞成一句“操作失败”。

/** 解析后的错误详情。 */
export interface ApiErrorDetail {
  /** 历史 HTTP 状态码；v2 单进程直调没有 HTTP 层，恒为 null */
  status: number | null;
  /** Rust 侧稳定错误码（如 `NOT_FOUND` / `INVALID_ARGS`）；无法解析为 null */
  code: string | null;
  /** 可读错误原文（已剥掉错误码前缀） */
  message: string;
}

/**
 * 解析 Tauri command 错误。
 *
 * 兼容三种形态：
 * 1. 旧格式 `{url} returned HTTP {status}: {body}`，body 是
 *    `{"error":{"code":"...","message":"..."}}`；
 * 2. v2 格式 `{CODE}: {message}`（Rust `ToolError` 的 Display）；
 * 3. 其他任意文本（证书、IO、panic 文本），原样返回。
 *
 * @param error 任意抛出值；字符串、Error 均可
 * @returns 状态码、错误码与可读原文
 */
export function parseHttpError(error: unknown): ApiErrorDetail {
  const raw = error instanceof Error ? error.message : String(error);
  const httpMatch = /returned HTTP (\d+): ([\s\S]*)$/.exec(raw);
  const status = httpMatch ? Number(httpMatch[1]) : null;
  const bodyText = httpMatch ? httpMatch[2] : raw;

  try {
    const parsed = JSON.parse(bodyText) as {
      error?: { code?: unknown; message?: unknown };
    };
    const code = typeof parsed.error?.code === "string" ? parsed.error.code : null;
    const message =
      typeof parsed.error?.message === "string" ? parsed.error.message : bodyText;
    return { status, code, message };
  } catch {
    // 不是 JSON：再尝试 v2 的 `CODE: message` 形态。
    const codeMatch = /^([A-Z][A-Z0-9_]*):\s*([\s\S]*)$/.exec(bodyText.trim());
    if (codeMatch) {
      return {
        status,
        code: codeMatch[1],
        message: codeMatch[2].trim() || bodyText,
      };
    }
    return { status, code: null, message: raw };
  }
}

/**
 * 判断错误是否是“会话不存在”。
 *
 * 三个来源都要认：Rust 错误码 `NOT_FOUND`、旧 HTTP 404、以及旧文案
 * `agent_not_found` / 中文 `不存在`。批量操作与卸载都靠它把
 * “记录已经被移除”当成成功或给出准确提示。
 *
 * @param error 任意抛出值
 * @returns true=会话已离线或被移除
 */
export function isAgentNotFound(error: unknown): boolean {
  const detail = parseHttpError(error);
  if (detail.code === "NOT_FOUND") return true;
  if (detail.status === 404) return true;
  const raw = error instanceof Error ? error.message : String(error);
  return /NOT_FOUND|agent_not_found|不存在/.test(raw);
}

/**
 * 常见 HTTP 状态码 → 中文提示。
 *
 * 保留给旧调用点：v2 直调不再产生 HTTP 状态码，但历史错误文本里可能仍有。
 *
 * @param status 状态码；null 表示没有 HTTP 层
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
