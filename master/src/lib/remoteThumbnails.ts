// 远程目标（SSH / RDP）连接缩略图的持久化与生成。
//
// - 存储键按 `protocol://host:port` 索引，与远程目标一致，后端落在 ts_settings；
// - RDP 连接期间把 WebGL/2D 画布缩成 640x360 JPEG；SSH 把终端最近输出渲染成同尺寸终端卡片；
// - 读取失败或尚未连接过都返回 null，由卡片回退图标，不阻塞列表渲染。
import { CMD, call } from "./commands";

/** 缩略图输出尺寸：与卡片 16:9 比例一致。 */
export const REMOTE_THUMB_WIDTH = 640;
/** 缩略图输出高度。 */
export const REMOTE_THUMB_HEIGHT = 360;
/** 远程连接缩略图刷新间隔：5 分钟（300 秒）更新一次。 */
export const REMOTE_THUMB_REFRESH_MS = 300_000;

/** 终端缩略图最多展示的行数。 */
const TERMINAL_THUMB_LINES = 16;
/** 终端缩略图单行字符上限。 */
const TERMINAL_THUMB_CHARS = 74;

/** 生成远程目标缩略图的稳定键；会话与卡片用同一 host/port 即可命中。 */
export function remoteThumbKey(protocol: "ssh" | "rdp", host: string, port: number): string {
  return `${protocol}://${host}:${port}`;
}

/** 生成 Agent 缩略图键；与后端 `core/src/dispatch/screenshot.rs` 写入的 `remote.thumb.agent://<id>` 对齐。 */
export function agentThumbKey(agentId: string): string {
  return `agent://${agentId.trim().toLowerCase()}`;
}

/** 读取上次连接保存的缩略图 data URL；没有或失败返回 null。 */
export async function loadRemoteThumbnail(key: string): Promise<string | null> {
  try {
    const value = await call<string | null>(CMD.remoteThumbGet, { key });
    return typeof value === "string" && value.length > 0 ? value : null;
  } catch {
    return null;
  }
}

/** 保存最近一次连接缩略图；写失败静默忽略，不影响当前会话。 */
export async function saveRemoteThumbnail(key: string, dataUrl: string): Promise<void> {
  try {
    await call<void>(CMD.remoteThumbSave, { key, dataUrl });
  } catch {
    // 缩略图是锦上添花，失败不打断用户连接
  }
}

/** 读取设计 token，缺失时使用兜底色，保证 canvas 在任何主题下都可绘制。 */
function cssToken(name: string, fallback: string): string {
  if (typeof document === "undefined") return fallback;
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

/** 创建 640x360 的离屏画布并返回 2D 上下文。 */
function createThumbContext(): { canvas: HTMLCanvasElement; ctx: CanvasRenderingContext2D } | null {
  const canvas = document.createElement("canvas");
  canvas.width = REMOTE_THUMB_WIDTH;
  canvas.height = REMOTE_THUMB_HEIGHT;
  const ctx = canvas.getContext("2d");
  return ctx ? { canvas, ctx } : null;
}

/** 把 RDP 画布按 contain 方式缩进 16:9 缩略图，返回 JPEG data URL。 */
export function encodeRdpThumbnail(source: HTMLCanvasElement): string | null {
  if (source.width <= 0 || source.height <= 0) return null;
  const target = createThumbContext();
  if (!target) return null;
  const { canvas, ctx } = target;
  ctx.fillStyle = cssToken("--navy", "#0b111c");
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  const scale = Math.min(canvas.width / source.width, canvas.height / source.height);
  const width = source.width * scale;
  const height = source.height * scale;
  try {
    ctx.drawImage(source, (canvas.width - width) / 2, (canvas.height - height) / 2, width, height);
    return canvas.toDataURL("image/jpeg", 0.8);
  } catch {
    return null;
  }
}

/** 把终端最近输出绘制成 16:9 终端风格缩略图，返回 JPEG data URL。 */
export function encodeTerminalThumbnail(lines: readonly string[], header: string): string | null {
  const cleaned = lines
    .map((line) => line.replace(/\s+$/, ""))
    .filter((line) => line.trim().length > 0)
    .slice(-TERMINAL_THUMB_LINES)
    .map((line) => (line.length > TERMINAL_THUMB_CHARS ? `${line.slice(0, TERMINAL_THUMB_CHARS - 1)}…` : line));
  if (cleaned.length === 0) return null;
  const target = createThumbContext();
  if (!target) return null;
  const { canvas, ctx } = target;
  const bg = cssToken("--ssh-term-bg", "#012456");
  const fg = cssToken("--ssh-term-fg", "#f2f7ff");
  const bar = cssToken("--ssh-term-bar", "#0a3a72");
  const muted = cssToken("--text-3", "#90a1b9");
  const mono = cssToken("--mono", "monospace");
  const accent = cssToken("--ssh-term-fg", "#f2f7ff");

  ctx.fillStyle = bg;
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  // 顶部标题条：Windows 深蓝风格顶栏（去 macOS 三色圆点）+ host:port 标题
  ctx.fillStyle = bar;
  ctx.fillRect(0, 0, canvas.width, 28);
  ctx.fillStyle = "rgba(255,255,255,0.14)";
  ctx.fillRect(0, 27, canvas.width, 1);
  ctx.fillStyle = fg;
  ctx.font = `600 11px ${mono}`;
  ctx.textBaseline = "middle";
  ctx.fillText(">_", 14, 14);
  ctx.fillStyle = muted;
  ctx.font = `11px ${mono}`;
  ctx.fillText(header, 38, 14);

  ctx.fillStyle = fg;
  ctx.font = `12px ${mono}`;
  ctx.textBaseline = "top";
  const startY = 46;
  const lineHeight = 18;
  cleaned.forEach((line, index) => {
    // 第一列带提示符色彩，仅作视觉区分
    if (index === 0 && line.startsWith("$ ")) {
      ctx.fillStyle = accent;
      ctx.fillText("$", 16, startY);
      ctx.fillStyle = fg;
      ctx.fillText(line.slice(2), 28, startY);
    } else {
      ctx.fillStyle = fg;
      ctx.fillText(line, 16, startY + index * lineHeight);
    }
  });
  return canvas.toDataURL("image/jpeg", 0.82);
}
