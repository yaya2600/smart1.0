//! Markdown 链接/图片 URL 协议白名单，避免模型输出触发系统自定义 URI scheme。

/** 链接允许的协议：只放行常规网页与邮件。 */
const ALLOWED_LINK_PROTOCOLS: ReadonlySet<string> = new Set(["http:", "https:", "mailto:"]);

/** 图片允许的协议：常规网页与受限的 base64 图片 data URL。 */
const ALLOWED_IMAGE_PROTOCOLS: ReadonlySet<string> = new Set(["http:", "https:", "data:"]);

/** 允许的 data URL 图片类型：只接受常见位图格式，拒绝 SVG/HTML 等可执行内容。 */
const SAFE_DATA_IMAGE_PATTERN = /^data:image\/(?:png|jpe?g|gif|webp);base64,/i;

/** 控制字符检测：URL 解析会静默剥离它们，可能把 `java\tscript:` 伪装成合法 scheme。 */
const CONTROL_CHAR_PATTERN = /[\u0000-\u001f\u007f]/;

/**
 * 校验 URL 协议并返回原始（去空白）字符串；相对路径与锚点按基准地址解析后放行。
 * @param raw 原始 URL
 * @param allowed 允许的协议集合
 */
function sanitizeUrl(raw: string | undefined | null, allowed: ReadonlySet<string>): string | undefined {
  if (typeof raw !== "string") return undefined;
  const trimmed = raw.trim();
  if (!trimmed || CONTROL_CHAR_PATTERN.test(trimmed)) return undefined;
  let parsed: URL;
  try {
    parsed = new URL(trimmed, "https://smartlink.invalid/");
  } catch {
    return undefined;
  }
  if (!allowed.has(parsed.protocol)) return undefined;
  if (parsed.protocol === "data:" && !SAFE_DATA_IMAGE_PATTERN.test(trimmed)) return undefined;
  return trimmed;
}

/** 校验 Markdown 链接地址：只放行 http/https/mailto 与站内相对链接。 */
export function safeMarkdownLinkHref(href: string | undefined): string | undefined {
  return sanitizeUrl(href, ALLOWED_LINK_PROTOCOLS);
}

/** 校验 Markdown 图片地址：只放行 http/https 与安全位图 data URL。 */
export function safeMarkdownImageSrc(src: string | undefined): string | undefined {
  return sanitizeUrl(src, ALLOWED_IMAGE_PROTOCOLS);
}
