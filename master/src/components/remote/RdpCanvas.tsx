// RDP 画面与键鼠交互壳组件（WP-5.1 拆瘦至 ~85 行）：
// 渲染流 / 声音 / 剪贴板由 useRdpStreams 隔离托管，键鼠与补松键在 useRdpInput，
// 尺寸自适应与 DPR 在 useRdpResize，光标 LRU 与轮询在 useRdpPointer。
// 页面铁律：只经 remoteApi / Tauri command 与后端通信，不出现 fetch / XHR / WebSocket。
import { useEffect, useRef } from "react";
import type { ClipboardBridge } from "./rdp/clipboard";
import type { RdpFrameSink } from "./rdp/rdpRenderer";
import { useRdpInput } from "./rdp/useRdpInput";
import { useRdpPointer } from "./rdp/useRdpPointer";
import { useRdpResize, type FrameSize } from "./rdp/useRdpResize";
import { useRdpStreams } from "./rdp/useRdpStreams";

/**
 * RDP 画面视图。
 * @param sessionId 后端会话 id；变化时清空帧尺寸与待发事件，重新挂接推送通道
 * @param active 所在标签是否可见；false 时停流、补松键并暂停外设通道
 */
export function RdpCanvas({ sessionId, active = true }: { sessionId: number; active?: boolean }) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const sinkRef = useRef<RdpFrameSink | null>(null);
  const frameSizeRef = useRef<FrameSize | null>(null);
  const bridgeRef = useRef<ClipboardBridge | null>(null);
  const aliveRef = useRef(true);
  const activeRef = useRef(active);
  activeRef.current = active;

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);

  // 切到该标签时把焦点交给画面容器，让键盘输入直接落入远端桌面。
  useEffect(() => {
    if (!active) return;
    hostRef.current?.focus({ preventScroll: true });
  }, [active, sessionId]);

  const layoutCanvas = useRdpResize(sessionId, hostRef, frameSizeRef, sinkRef);

  const input = useRdpInput({
    sessionId,
    active,
    hostRef,
    canvasRef,
    frameSizeRef,
    bridgeRef,
    aliveRef,
  });

  const { hasFrame, fpsBadge } = useRdpStreams({
    sessionId,
    active,
    canvasRef,
    frameSizeRef,
    sinkRef,
    bridgeRef,
    aliveRef,
    activeRef,
    layoutCanvas,
    onFrameSizeChange: input.flushPendingDown,
    sendPasteKeys: input.sendPasteKeys,
    cancelPaste: input.cancelPaste,
  });

  useRdpPointer(sessionId, active, canvasRef);

  return (
    <div
      ref={hostRef}
      className="rdp-canvas-host"
      tabIndex={0}
      role="application"
      aria-label="远程桌面画面"
      onKeyDown={input.handleKeyDown}
      onKeyUp={input.handleKeyUp}
      onCompositionEnd={input.handleCompositionEnd}
    >
      <canvas
        ref={canvasRef}
        className="rdp-canvas"
        onPointerMove={input.handlePointerMove}
        onPointerDown={input.handlePointerDown}
        onPointerUp={input.handlePointerUp}
        onPointerCancel={input.handlePointerCancel}
        onLostPointerCapture={input.handleLostPointerCapture}
        onContextMenu={(event) => event.preventDefault()}
      />
      {hasFrame && fpsBadge !== null ? (
        <div className="rdp-fps-badge">{fpsBadge} FPS</div>
      ) : null}
      {hasFrame ? null : <div className="rdp-placeholder">等待远端画面…</div>}
    </div>
  );
}
