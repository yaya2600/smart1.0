// RDP 三路实时流订阅（画面 / 声音 / 剪贴板）与 FPS 统计（WP-5.1）。
// 声音与剪贴板默认开启、各自独立隔离：任一外设通道失败只记日志静默降级，绝不拖垮主画面与键鼠。
import { useEffect, useRef, useState, type MutableRefObject, type RefObject } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { CMD } from "../../../lib/commands";
import { useToast } from "../../ui/toast";
import { isAudioMuted, subscribeAudioMuted } from "./audioMute";
import {
  installClipboardBridge,
  type ClipboardBridge,
  type RdpClipboardPayload,
  type SystemClipboardContent,
} from "./clipboard";
import { parseFrameUpdate } from "./frameProtocol";
import { createRdpAudioPlayer, type RdpAudioPlayer } from "./rdpAudio";
import { createRdpFrameSink, type RdpFrameSink } from "./rdpRenderer";
import type { FrameSize } from "./useRdpResize";

/** 帧率徽标刷新间隔（毫秒）。 */
const FPS_WINDOW_MS = 1000;

export interface UseRdpStreamsOptions {
  sessionId: number;
  active: boolean;
  canvasRef: RefObject<HTMLCanvasElement | null>;
  frameSizeRef: MutableRefObject<FrameSize | null>;
  sinkRef: MutableRefObject<RdpFrameSink | null>;
  audioPlayerRef: MutableRefObject<RdpAudioPlayer | null>;
  bridgeRef: MutableRefObject<ClipboardBridge | null>;
  aliveRef: MutableRefObject<boolean>;
  activeRef: MutableRefObject<boolean>;
  layoutCanvas: () => void;
  onFrameSizeChange: () => void;
  sendPasteKeys: () => void;
  cancelPaste: () => void;
}

export interface RdpStreamsState {
  hasFrame: boolean;
  fpsBadge: number | null;
}

/** 挂接 RDP 画面、声音与剪贴板三条 Tauri Channel。 */
export function useRdpStreams({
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
  onFrameSizeChange,
  sendPasteKeys,
  cancelPaste,
}: UseRdpStreamsOptions): RdpStreamsState {
  const toast = useToast();
  const toastRef = useRef(toast);
  toastRef.current = toast;
  const sequenceRef = useRef(0);
  const sinkWarnedRef = useRef(false);
  const frameCountRef = useRef(0);
  const [hasFrame, setHasFrame] = useState(false);
  const [fpsBadge, setFpsBadge] = useState<number | null>(null);

  useEffect(() => {
    frameSizeRef.current = null;
    sequenceRef.current = 0;
    sinkWarnedRef.current = false;
    setHasFrame(false);
  }, [frameSizeRef, sessionId]);

  // 1. 画面通道（WebGL2 优先，回落 2D）。
  useEffect(() => {
    if (!active) return;
    const canvas = canvasRef.current;
    if (canvas === null) return;

    let cancelled = false;
    const sink = createRdpFrameSink(canvas);
    sinkRef.current = sink;
    sequenceRef.current = 0;

    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (buffer) => {
      if (cancelled) return;
      try {
        const update = parseFrameUpdate(buffer);
        if (update === null || update.sequence <= sequenceRef.current) return;
        sequenceRef.current = update.sequence;

        const size = frameSizeRef.current;
        if (size === null || size.width !== update.width || size.height !== update.height) {
          frameSizeRef.current = { width: update.width, height: update.height };
          layoutCanvas();
          onFrameSizeChange();
        }
        sink.draw(update);
        frameCountRef.current += 1;
        setHasFrame(true);
      } catch (error: unknown) {
        console.warn("RDP 画面帧处理异常，已跳过本帧：", error);
      }
    };

    void invoke<void>(CMD.remoteRdpAttach, { sessionId, onFrame: channel }).catch(
      (error: unknown) => {
        if (cancelled || sinkWarnedRef.current) return;
        sinkWarnedRef.current = true;
        console.warn("RDP 画面通道订阅失败：", error);
      },
    );

    return () => {
      cancelled = true;
      channel.onmessage = () => {};
      sink.dispose();
      sinkRef.current = null;
    };
  }, [active, canvasRef, frameSizeRef, layoutCanvas, onFrameSizeChange, sessionId, sinkRef]);

  // 2. 声音通道（默认开启，Web Audio 不可用或通道故障时静默降级）。
  useEffect(() => {
    if (!active) return;
    const player = createRdpAudioPlayer();
    if (player === null) return;
    let cancelled = false;
    audioPlayerRef.current = player;
    player.setMuted(isAudioMuted());

    const unsubscribe = subscribeAudioMuted(() => player.setMuted(isAudioMuted()));
    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (buffer) => {
      if (cancelled) return;
      try {
        player.push(buffer);
      } catch (error: unknown) {
        console.warn("RDP 声音块处理异常，已跳过：", error);
      }
    };
    void invoke<void>(CMD.remoteRdpAudioAttach, { sessionId, onAudio: channel }).catch(
      (error: unknown) => {
        if (!cancelled) console.warn("RDP 声音通道订阅失败：", error);
      },
    );

    return () => {
      cancelled = true;
      channel.onmessage = () => {};
      unsubscribe();
      if (audioPlayerRef.current === player) audioPlayerRef.current = null;
      player.dispose();
    };
  }, [active, audioPlayerRef, sessionId]);

  // 3. 剪贴板通道（默认开启，单向故障静默降级；isActive 始终校验 aliveRef && activeRef，W7）。
  useEffect(() => {
    if (!active) return;
    let cancelled = false;

    const bridge = installClipboardBridge({
      pushText: (text) => invoke<void>(CMD.remoteRdpClipboardSet, { sessionId, text }),
      pushFiles: (paths) => invoke<void>(CMD.remoteRdpClipboardSetFiles, { sessionId, paths }),
      pasteKeys: sendPasteKeys,
      onPasteCancel: cancelPaste,
      isActive: () => aliveRef.current && activeRef.current,
      readSystemClipboard: () => invoke<SystemClipboardContent>(CMD.systemClipboardRead),
      writeSystemText: (text) => invoke<void>(CMD.systemClipboardWriteText, { text }),
      writeSystemFiles: (paths) => invoke<void>(CMD.systemClipboardWriteFiles, { paths }),
      onRemoteFilesSynced: (count) => {
        toastRef.current(`已同步 ${count} 个远端文件到本机剪贴板，可直接粘贴`, "info");
      },
    });
    bridgeRef.current = bridge;

    const channel = new Channel<RdpClipboardPayload>();
    channel.onmessage = (payload) => {
      if (cancelled) return;
      try {
        bridge.acceptRemotePayload(payload);
      } catch (error: unknown) {
        console.warn("RDP 剪贴板回流处理异常：", error);
      }
    };
    void invoke<void>(CMD.remoteRdpClipboardAttach, { sessionId, onPayload: channel }).catch(
      (error: unknown) => {
        if (!cancelled) console.warn("RDP 剪贴板通道订阅失败：", error);
      },
    );

    // 窗口获焦 / 切回前台时自动把本机最新剪贴板同步到远端，让右键粘贴与 Ctrl+V 一样即用。
    const syncLocal = () => {
      if (!cancelled) void bridge.syncLocalClipboard(true);
    };
    const handleVisibility = () => {
      if (document.visibilityState === "visible") syncLocal();
    };
    syncLocal();
    window.addEventListener("focus", syncLocal);
    document.addEventListener("visibilitychange", handleVisibility);

    return () => {
      cancelled = true;
      window.removeEventListener("focus", syncLocal);
      document.removeEventListener("visibilitychange", handleVisibility);
      channel.onmessage = () => {};
      if (bridgeRef.current === bridge) bridgeRef.current = null;
      bridge.dispose();
    };
  }, [active, activeRef, aliveRef, bridgeRef, cancelPaste, sendPasteKeys, sessionId]);

  // 4. FPS 统计窗口。
  useEffect(() => {
    if (!active) {
      frameCountRef.current = 0;
      setFpsBadge(null);
      return;
    }
    const timer = window.setInterval(() => {
      const count = frameCountRef.current;
      frameCountRef.current = 0;
      setFpsBadge(count);
    }, FPS_WINDOW_MS);
    return () => window.clearInterval(timer);
  }, [active, sessionId]);

  return { hasFrame, fpsBadge };
}
