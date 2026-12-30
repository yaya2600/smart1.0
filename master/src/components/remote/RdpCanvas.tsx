// RDP 画面与键鼠交互壳组件（WP-5.1 拆瘦至 ~85 行）：
// 渲染流 / 声音 / 剪贴板由 useRdpStreams 隔离托管，键鼠与补松键在 useRdpInput，
// 尺寸自适应与 DPR 在 useRdpResize，光标 LRU 与轮询在 useRdpPointer。
// 页面铁律：只经 remoteApi / Tauri command 与后端通信，不出现 fetch / XHR / WebSocket。
import { useCallback, useEffect, useRef } from "react";
import { RotateCw } from "lucide-react";
import { Button } from "../ui/button";
import type { RemoteSessionState } from "../../lib/remoteApi";
import { REMOTE_THUMB_REFRESH_MS, encodeRdpThumbnail, saveRemoteThumbnail } from "../../lib/remoteThumbnails";
import type { ClipboardBridge } from "./rdp/clipboard";
import type { RdpAudioPlayer } from "./rdp/rdpAudio";
import type { RdpFrameSink } from "./rdp/rdpRenderer";
import { useRdpInput } from "./rdp/useRdpInput";
import { useRdpPointer } from "./rdp/useRdpPointer";
import { useRdpResize, type FrameSize } from "./rdp/useRdpResize";
import { useRdpStreams } from "./rdp/useRdpStreams";

export interface RdpCanvasProps {
  /** 后端会话 id；变化时清空帧尺寸与待发事件，重新挂接推送通道 */
  sessionId: number;
  /** 所在标签是否可见且已离开 connecting；false 时停流、补松键并暂停外设通道 */
  active?: boolean;
  /** 后端会话状态；connecting/failed/closed 时展示明确状态横幅 */
  sessionState?: RemoteSessionState;
  /** 是否正在执行一键重连 */
  reconnecting?: boolean;
  /** 断线后点击「重新连接」的回调 */
  onReconnect?: () => void;
  /** 连接缩略图持久化键（protocol://host:port）；缺省时不保存缩略图 */
  thumbKey?: string;
}

/**
 * RDP 画面视图。
 */
export function RdpCanvas({
  sessionId,
  active = true,
  sessionState,
  reconnecting = false,
  onReconnect,
  thumbKey,
}: RdpCanvasProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const sinkRef = useRef<RdpFrameSink | null>(null);
  const audioPlayerRef = useRef<RdpAudioPlayer | null>(null);
  const frameSizeRef = useRef<FrameSize | null>(null);
  const bridgeRef = useRef<ClipboardBridge | null>(null);
  const aliveRef = useRef(true);
  const activeRef = useRef(active);
  activeRef.current = active;
  const disconnected = sessionState === "failed" || sessionState === "closed";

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

  const layoutCanvas = useRdpResize(sessionId, active, hostRef, frameSizeRef, sinkRef);

  const input = useRdpInput({
    sessionId,
    active,
    hostRef,
    canvasRef,
    frameSizeRef,
    audioPlayerRef,
    bridgeRef,
    aliveRef,
  });

  const { hasFrame, fpsBadge } = useRdpStreams({
    sessionId,
    active,
    canvasRef,
    frameSizeRef,
    sinkRef,
    audioPlayerRef,
    bridgeRef,
    aliveRef,
    activeRef,
    layoutCanvas,
    onFrameSizeChange: input.flushPendingDown,
    sendPasteKeys: input.sendPasteKeys,
    cancelPaste: input.cancelPaste,
  });

  useRdpPointer(sessionId, active, canvasRef);

  // 连接期间定期把最新画面保存为远程目标缩略图；切走标签或断线前补存最后一次。
  const captureThumbnail = useCallback(() => {
    if (!thumbKey) return;
    const canvas = canvasRef.current;
    if (!canvas || canvas.width === 0 || canvas.height === 0) return;
    const dataUrl = encodeRdpThumbnail(canvas);
    if (dataUrl) void saveRemoteThumbnail(thumbKey, dataUrl);
  }, [thumbKey]);

  useEffect(() => {
    if (!thumbKey || !active || !hasFrame || disconnected) return;
    const first = setTimeout(captureThumbnail, 800);
    const timer = setInterval(captureThumbnail, REMOTE_THUMB_REFRESH_MS);
    return () => {
      clearTimeout(first);
      clearInterval(timer);
      captureThumbnail();
    };
  }, [active, captureThumbnail, disconnected, hasFrame, thumbKey]);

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
      onFocus={() => void bridgeRef.current?.syncLocalClipboard()}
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
      {disconnected ? (
        <div className="ssh-disconnect-banner absolute inset-x-0 top-0 z-10" role="status">
          <span className="ssh-disconnect-banner-text">
            <span className="ssh-disconnect-dot" aria-hidden="true" />
            RDP 连接已断开
          </span>
          {onReconnect && (
            <Button
              type="button"
              variant="primary"
              size="sm"
              className="h-6 gap-1 px-2.5 text-xs"
              disabled={reconnecting}
              onClick={onReconnect}
            >
              <RotateCw className={reconnecting ? "h-3 w-3 animate-spin" : "h-3 w-3"} />
              {reconnecting ? "正在重连…" : "重新连接"}
            </Button>
          )}
        </div>
      ) : null}
      {hasFrame && fpsBadge !== null ? (
        <div className="rdp-fps-badge">{fpsBadge} FPS</div>
      ) : null}
      {hasFrame ? null : (
        <div className="rdp-placeholder">
          {sessionState === "connecting" ? "正在建立 RDP 连接…" : "等待远端画面…"}
        </div>
      )}
    </div>
  );
}
