// RDP 画布等比排布、DPR 变化监听与防抖尺寸上报（WP-5.1 / W14 / P2-7）。
import { useCallback, useEffect, useRef, type MutableRefObject, type RefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { CMD } from "../../../lib/commands";
import type { RdpFrameSink } from "./rdpRenderer";

/** 拖窗防抖时长（毫秒）。 */
const RESIZE_DEBOUNCE_MS = 300;
/** 任一维变化不超过该阈值不重排远端，避免逐像素抖动。 */
const RESIZE_MIN_DELTA_PX = 8;
/** RDP 桌面宽高偶数对齐步长。 */
const RDP_SIZE_ALIGN = 2;
/** 远端桌面单边上限，与后端 MAX_RDP_DIMENSION 一致。 */
const MAX_RDP_DIMENSION = 4096;

/** 已绘制帧的原生像素尺寸。 */
export interface FrameSize {
  width: number;
  height: number;
}

function alignToEven(value: number): number {
  return Math.floor(value / RDP_SIZE_ALIGN) * RDP_SIZE_ALIGN;
}

/**
 * 管理 RDP 画布等比布局、DPR 切换重绘与防抖远端 resize 上报。
 * 返回 `layoutCanvas` 供首帧/分辨率变化时立刻调用。
 */
export function useRdpResize(
  sessionId: number,
  active: boolean,
  hostRef: RefObject<HTMLDivElement | null>,
  frameSizeRef: MutableRefObject<FrameSize | null>,
  sinkRef: MutableRefObject<RdpFrameSink | null>,
): () => void {
  const lastReportedSizeRef = useRef<FrameSize | null>(null);
  const activeRef = useRef(active);
  activeRef.current = active;

  useEffect(() => {
    lastReportedSizeRef.current = null;
  }, [sessionId]);

  const layoutCanvas = useCallback(() => {
    const host = hostRef.current;
    const frame = frameSizeRef.current;
    if (host === null || frame === null) return;
    const hostWidth = host.clientWidth;
    const hostHeight = host.clientHeight;
    if (hostWidth <= 0 || hostHeight <= 0) return;

    const scale = Math.min(hostWidth / frame.width, hostHeight / frame.height);
    const cssWidth = Math.max(1, Math.floor(frame.width * scale));
    const cssHeight = Math.max(1, Math.floor(frame.height * scale));
    sinkRef.current?.resize(cssWidth, cssHeight);
  }, [frameSizeRef, hostRef, sinkRef]);

  // 监听跨屏拖动导致的 devicePixelRatio 变化，立即重设后备缓冲保证画面清晰。
  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    let disposed = false;
    let media: MediaQueryList | null = null;

    const watchDpr = () => {
      if (disposed) return;
      media = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
      media.addEventListener("change", handleDprChange, { once: true });
    };
    const handleDprChange = () => {
      if (disposed) return;
      layoutCanvas();
      watchDpr();
    };
    watchDpr();

    return () => {
      disposed = true;
      media?.removeEventListener("change", handleDprChange);
    };
  }, [layoutCanvas]);

  // 容器尺寸变化：立即重排画布，静默 300ms 后走 CMD.remoteRdpResize 上报远端。
  useEffect(() => {
    const host = hostRef.current;
    if (host === null) return;

    let cancelled = false;
    let timer: number | null = null;

    const reportSize = () => {
      if (cancelled || !activeRef.current) return;
      const width = alignToEven(host.clientWidth);
      const height = alignToEven(host.clientHeight);
      if (width <= 0 || height <= 0 || width > MAX_RDP_DIMENSION || height > MAX_RDP_DIMENSION) {
        return;
      }
      const last = lastReportedSizeRef.current;
      if (
        last !== null &&
        Math.abs(width - last.width) <= RESIZE_MIN_DELTA_PX &&
        Math.abs(height - last.height) <= RESIZE_MIN_DELTA_PX
      ) {
        return;
      }

      lastReportedSizeRef.current = { width, height };
      void invoke<void>(CMD.remoteRdpResize, { sessionId, width, height }).catch((error: unknown) => {
        // W14：仅当仍在同一会话周期内才清缓存重试，避免旧会话迟到失败串写新会话记录。
        if (!cancelled) {
          lastReportedSizeRef.current = null;
          console.warn("RDP 尺寸上报失败，等下次尺寸变化重试：", error);
        }
      });
    };

    const observer = new ResizeObserver(() => {
      layoutCanvas();
      if (!activeRef.current) return;
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        timer = null;
        reportSize();
      }, RESIZE_DEBOUNCE_MS);
    });
    observer.observe(host);

    if (active) {
      layoutCanvas();
      timer = window.setTimeout(() => {
        timer = null;
        reportSize();
      }, RESIZE_DEBOUNCE_MS);
    }

    return () => {
      cancelled = true;
      observer.disconnect();
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [active, hostRef, layoutCanvas, sessionId]);

  return layoutCanvas;
}
