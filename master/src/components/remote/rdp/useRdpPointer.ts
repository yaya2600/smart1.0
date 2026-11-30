// RDP 远端光标低频轮询与 LRU 位图缓存（WP-5.1 / W14）。
// 修复 W14：加 inFlightRef 守卫避免 IPC 积压；加 32 条 LRU 缓存避免频繁切光标重复编码 PNG。
import { useEffect, useRef, type RefObject } from "react";
import { remoteApi, type PointerView } from "../../../lib/remoteApi";

/** 光标状态轮询间隔（毫秒）。 */
const POINTER_POLL_MS = 150;
/** 默认系统光标；无法自绘时回落。 */
const CURSOR_DEFAULT = "default";
/** 远端隐藏光标时的 CSS 值。 */
const CURSOR_HIDDEN = "none";
/** RGBA 每像素字节数。 */
const RGBA_BYTES_PER_PIXEL = 4;
/** FNV-1a 32 位偏移基数与质数。 */
const FNV_OFFSET_BASIS_32 = 0x811c9dc5;
const FNV_PRIME_32 = 0x01000193;
/** 光标位图 LRU 缓存上限：足够覆盖常规箭头/手型/文本/缩放光标，又不泄漏内存。 */
const CURSOR_LRU_LIMIT = 32;

function cursorCacheKey(pointer: PointerView): string {
  const base64 = pointer.rgbaBase64 ?? "";
  let hash = FNV_OFFSET_BASIS_32;
  for (let index = 0; index < base64.length; index += 1) {
    hash ^= base64.charCodeAt(index);
    hash = Math.imul(hash, FNV_PRIME_32) >>> 0;
  }
  return `${pointer.width ?? 0}x${pointer.height ?? 0}@${pointer.hotspotX ?? 0},${pointer.hotspotY ?? 0}#${base64.length}#${hash}`;
}

function buildCursorCss(pointer: PointerView): string | null {
  const width = pointer.width ?? 0;
  const height = pointer.height ?? 0;
  if (width <= 0 || height <= 0 || pointer.rgbaBase64 === null) return null;
  let binary: string;
  try {
    binary = atob(pointer.rgbaBase64);
  } catch {
    return null;
  }
  if (binary.length !== width * height * RGBA_BYTES_PER_PIXEL) return null;
  const pixels = new Uint8ClampedArray(binary.length);
  for (let index = 0; index < binary.length; index += 1) {
    pixels[index] = binary.charCodeAt(index);
  }
  const offscreen = document.createElement("canvas");
  offscreen.width = width;
  offscreen.height = height;
  const context = offscreen.getContext("2d");
  if (context === null) return null;
  context.putImageData(new ImageData(pixels, width, height), 0, 0);
  const url = offscreen.toDataURL("image/png");
  return `url(${url}) ${pointer.hotspotX ?? 0} ${pointer.hotspotY ?? 0}, ${CURSOR_DEFAULT}`;
}

/** 订阅并更新远端位图光标。 */
export function useRdpPointer(
  sessionId: number,
  active: boolean,
  canvasRef: RefObject<HTMLCanvasElement | null>,
): void {
  const lruRef = useRef<Map<string, string | null>>(new Map());

  // 切会话清空光标缓存并恢复默认系统光标。
  useEffect(() => {
    lruRef.current.clear();
    if (canvasRef.current !== null) {
      canvasRef.current.style.cursor = CURSOR_DEFAULT;
    }
  }, [canvasRef, sessionId]);

  useEffect(() => {
    if (!active) return;
    let stopped = false;
    let inFlight = false;

    const applyCursor = (canvas: HTMLCanvasElement, pointer: PointerView) => {
      if (pointer.kind === "hidden") {
        canvas.style.cursor = CURSOR_HIDDEN;
        return;
      }
      if (pointer.kind === "default") {
        canvas.style.cursor = CURSOR_DEFAULT;
        return;
      }
      if (pointer.kind !== "bitmap") return;

      const key = cursorCacheKey(pointer);
      const cache = lruRef.current;
      let css: string | null;
      if (cache.has(key)) {
        css = cache.get(key) ?? null;
        // LRU 触碰刷新顺序。
        cache.delete(key);
        cache.set(key, css);
      } else {
        css = buildCursorCss(pointer);
        if (cache.size >= CURSOR_LRU_LIMIT) {
          const oldest = cache.keys().next().value;
          if (oldest !== undefined) cache.delete(oldest);
        }
        cache.set(key, css);
      }
      canvas.style.cursor = css ?? CURSOR_DEFAULT;
    };

    const poll = () => {
      // W14：上一轮 IPC 尚未回来时跳过，防止慢主机场景堆积并发请求。
      if (stopped || inFlight) return;
      inFlight = true;
      void remoteApi
        .rdpPointer(sessionId)
        .then((pointer) => {
          if (stopped || pointer === null || canvasRef.current === null) return;
          applyCursor(canvasRef.current, pointer);
        })
        .catch(() => {
          // 光标是装饰性状态，取不到就维持上一张，不上报错误。
        })
        .finally(() => {
          inFlight = false;
        });
    };

    poll();
    const timer = window.setInterval(poll, POINTER_POLL_MS);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [active, canvasRef, sessionId]);
}
