// RDP 远端光标 Tauri 2 二进制 Channel 推流与 LRU 位图缓存（零轮询、零 Base64）。
import { useEffect, useRef, type RefObject } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { CMD } from "../../../lib/commands";

/** 二进制光标帧头字节数：kind(1) + pad(1) + x/y/w/h/hotX/hotY(12)。 */
const POINTER_HEADER_BYTES = 14;
/** 光标类型线编码（与 Rust `remote_pointer.rs` 一致）。 */
const KIND_DEFAULT = 0;
const KIND_HIDDEN = 1;
const KIND_BITMAP = 3;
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

interface DecodedBitmapPointer {
  width: number;
  height: number;
  hotspotX: number;
  hotspotY: number;
  rgba: Uint8Array;
}

function cursorCacheKey(pointer: DecodedBitmapPointer): string {
  let hash = FNV_OFFSET_BASIS_32;
  for (let index = 0; index < pointer.rgba.length; index += 1) {
    hash ^= pointer.rgba[index];
    hash = Math.imul(hash, FNV_PRIME_32) >>> 0;
  }
  return `${pointer.width}x${pointer.height}@${pointer.hotspotX},${pointer.hotspotY}#${pointer.rgba.length}#${hash}`;
}

function buildCursorCss(pointer: DecodedBitmapPointer): string | null {
  const { width, height, hotspotX, hotspotY, rgba } = pointer;
  if (width <= 0 || height <= 0 || rgba.length !== width * height * RGBA_BYTES_PER_PIXEL) {
    return null;
  }
  const offscreen = document.createElement("canvas");
  offscreen.width = width;
  offscreen.height = height;
  const context = offscreen.getContext("2d");
  if (context === null) return null;
  context.putImageData(new ImageData(new Uint8ClampedArray(rgba), width, height), 0, 0);
  const url = offscreen.toDataURL("image/png");
  return `url(${url}) ${hotspotX} ${hotspotY}, ${CURSOR_DEFAULT}`;
}

/** 订阅并实时更新远端位图光标（Tauri 2 二进制 Channel 推流）。 */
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

    const applyWire = (canvas: HTMLCanvasElement, bytes: Uint8Array) => {
      if (bytes.length < POINTER_HEADER_BYTES) return;
      const view = new DataView(bytes.buffer, bytes.byteOffset, POINTER_HEADER_BYTES);
      const kind = view.getUint8(0);
      if (kind === KIND_HIDDEN) {
        canvas.style.cursor = CURSOR_HIDDEN;
        return;
      }
      if (kind === KIND_DEFAULT) {
        canvas.style.cursor = CURSOR_DEFAULT;
        return;
      }
      if (kind !== KIND_BITMAP) return;

      const pointer: DecodedBitmapPointer = {
        width: view.getUint16(6, true),
        height: view.getUint16(8, true),
        hotspotX: view.getUint16(10, true),
        hotspotY: view.getUint16(12, true),
        rgba: bytes.subarray(POINTER_HEADER_BYTES),
      };
      const key = cursorCacheKey(pointer);
      const cache = lruRef.current;
      let css: string | null;
      if (cache.has(key)) {
        css = cache.get(key) ?? null;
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

    const onPointer = new Channel<ArrayBuffer | Uint8Array>();
    onPointer.onmessage = (payload) => {
      if (stopped || canvasRef.current === null) return;
      const bytes = payload instanceof Uint8Array ? payload : new Uint8Array(payload);
      applyWire(canvasRef.current, bytes);
    };

    void invoke<void>(CMD.remoteRdpPointerAttach, { sessionId, onPointer }).catch(() => {
      // 光标是装饰性状态，通道挂载失败时维持系统默认光标，不影响主画面。
    });

    return () => {
      stopped = true;
      onPointer.onmessage = () => {};
    };
  }, [active, canvasRef, sessionId]);
}
