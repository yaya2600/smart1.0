/**
 * SSH 终端交互纯逻辑（WP-3.1）与工作台全屏快捷键门控（W16）。
 *
 * 全部保持零 DOM / 零 xterm 耦合，便于 `node --experimental-strip-types --test` 直接验证。
 */

/** 默认字号（px）。 */
export const DEFAULT_SSH_FONT_SIZE = 13;
/** 最小字号（px）。 */
export const MIN_SSH_FONT_SIZE = 10;
/** 最大字号（px）。 */
export const MAX_SSH_FONT_SIZE = 24;

/** 终端缓冲区单条搜索命中（0-based 行号与列号）。 */
export interface TerminalMatch {
  row: number;
  col: number;
  length: number;
}

/** 单行内的 URL 匹配（1-based 起止列号，直接对应 xterm `IBufferRange`）。 */
export interface WebLinkMatch {
  text: string;
  startCol: number;
  endCol: number;
}

/** 限制字号在合理可读区间内。 */
export function clampSshFontSize(size: number): number {
  if (!Number.isFinite(size)) return DEFAULT_SSH_FONT_SIZE;
  return Math.min(MAX_SSH_FONT_SIZE, Math.max(MIN_SSH_FONT_SIZE, Math.round(size)));
}

/** 按步进调整字号（`delta > 0` 放大，`< 0` 缩小，`0` 复原默认）。 */
export function stepSshFontSize(current: number, delta: number): number {
  if (delta === 0) return DEFAULT_SSH_FONT_SIZE;
  return clampSshFontSize(current + delta);
}

/**
 * 在终端文本行数组中执行大小写不敏感子串搜索。
 * 空查询返回空数组；同一行多个命中按从左到右不重叠顺序收集。
 */
export function findTerminalMatches(lines: readonly string[], query: string): TerminalMatch[] {
  const needle = query.trim().toLowerCase();
  if (needle.length === 0) return [];
  const matches: TerminalMatch[] = [];
  for (let row = 0; row < lines.length; row += 1) {
    const hay = lines[row].toLowerCase();
    let offset = 0;
    while (offset <= hay.length - needle.length) {
      const idx = hay.indexOf(needle, offset);
      if (idx === -1) break;
      matches.push({ row, col: idx, length: needle.length });
      offset = idx + needle.length;
    }
  }
  return matches;
}

/** 循环步进搜索命中下标；无命中返回 -1。 */
export function stepMatchIndex(
  total: number,
  current: number,
  direction: "next" | "prev",
): number {
  if (total <= 0) return -1;
  if (current < 0 || current >= total) {
    return direction === "next" ? 0 : total - 1;
  }
  return direction === "next" ? (current + 1) % total : (current - 1 + total) % total;
}

const URL_PATTERN = /https?:\/\/[^\s<>"'`]+/gi;
const TRAILING_PUNCTUATION = /[.,;:!?)\]}]+$/;

/**
 * 提取单行里的 HTTP/HTTPS 链接，并剥离行尾标点（避免把句号、右括号粘进 URL）。
 * 返回 1-based `startCol` / `endCol`，可直接构造 xterm `ILink.range`。
 */
export function findWebLinksInLine(line: string): WebLinkMatch[] {
  const out: WebLinkMatch[] = [];
  URL_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = URL_PATTERN.exec(line)) !== null) {
    const raw = match[0];
    const cleaned = raw.replace(TRAILING_PUNCTUATION, "");
    if (cleaned.length <= "https://".length) continue;
    const startCol = match.index + 1;
    out.push({
      text: cleaned,
      startCol,
      endCol: startCol + cleaned.length - 1,
    });
  }
  return out;
}

/** 键盘事件最小形状（避免单测依赖浏览器 DOM）。 */
export interface FullscreenShortcutContext {
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey?: boolean;
  metaKey?: boolean;
  key: string;
  dockOpen: boolean;
  targetTagName: string | null;
  targetIsContentEditable: boolean;
  targetIsXtermTextarea: boolean;
}

/**
 * 判断 `Ctrl+Shift+F` 是否应由会话坞接管为全屏切换（W16）。
 *
 * 规则：
 * 1. 会话坞未打开（0 活跃标签视图）时忽略，绝不强行弹开空坞；
 * 2. 焦点位于 SSH xterm 输入框（`.xterm-helper-textarea`）时放行给 SSH 终端搜索，不截胡；
 * 3. 焦点位于普通表单控件（INPUT/TEXTAREA/SELECT/contentEditable）时忽略；
 * 4. 其余场景（例如 RDP 画布、Agent 面板、坞头）命中并返回 `true`，由调用方 `preventDefault + stopPropagation`
 *    阻断事件向下穿透到 RDP 画布。
 */
export function shouldHandleDockFullscreenShortcut(ctx: FullscreenShortcutContext): boolean {
  if (!ctx.dockOpen) return false;
  if (!ctx.ctrlKey || !ctx.shiftKey || ctx.altKey || ctx.metaKey) return false;
  if (ctx.key.toLowerCase() !== "f") return false;
  if (ctx.targetIsXtermTextarea) return false;
  if (ctx.targetIsContentEditable) return false;
  const tag = ctx.targetTagName?.toUpperCase() ?? "";
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return false;
  return true;
}
