// RDP 键鼠输入队列、IME 组合放行、粘贴状态机与全量补松键（WP-5.1 / W6 / W8 / W9 / W14）。
import {
  useCallback,
  useEffect,
  useRef,
  type CompositionEvent as ReactCompositionEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MutableRefObject,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
} from "react";
import { remoteApi, type RdpInputEvent } from "../../../lib/remoteApi";
import type { ClipboardBridge } from "./clipboard";
import type { RdpAudioPlayer } from "./rdpAudio";
import {
  isCtrlOrMetaCode,
  isLocalPasteShortcut,
  resolveDomKeyCode,
  shouldPassThroughIme,
} from "./rdpKeyMap";
import type { FrameSize } from "./useRdpResize";

/** 鼠标移动节流（毫秒）：33ms 内只发一次，避免每个像素都触发 IPC。 */
const MOUSE_MOVE_THROTTLE_MS = 33;

interface RemotePoint {
  x: number;
  y: number;
}

type MouseButton = "left" | "right" | "middle";

function mouseButtonName(button: number): MouseButton | null {
  if (button === 0) return "left";
  if (button === 1) return "middle";
  if (button === 2) return "right";
  return null;
}

function frameCenterPoint(frame: FrameSize | null): RemotePoint | null {
  if (frame === null || frame.width <= 0 || frame.height <= 0) return null;
  return { x: Math.floor((frame.width - 1) / 2), y: Math.floor((frame.height - 1) / 2) };
}

export interface UseRdpInputOptions {
  sessionId: number;
  active: boolean;
  hostRef: RefObject<HTMLDivElement | null>;
  canvasRef: RefObject<HTMLCanvasElement | null>;
  frameSizeRef: MutableRefObject<FrameSize | null>;
  audioPlayerRef: MutableRefObject<RdpAudioPlayer | null>;
  bridgeRef: MutableRefObject<ClipboardBridge | null>;
  aliveRef: MutableRefObject<boolean>;
}

export interface RdpInputHandlers {
  sendPasteKeys: () => void;
  cancelPaste: () => void;
  flushPendingDown: () => void;
  handlePointerMove: (event: ReactPointerEvent<HTMLCanvasElement>) => void;
  handlePointerDown: (event: ReactPointerEvent<HTMLCanvasElement>) => void;
  handlePointerUp: (event: ReactPointerEvent<HTMLCanvasElement>) => void;
  handlePointerCancel: () => void;
  handleLostPointerCapture: () => void;
  handleKeyDown: (event: ReactKeyboardEvent<HTMLDivElement>) => void;
  handleKeyUp: (event: ReactKeyboardEvent<HTMLDivElement>) => void;
  handleCompositionEnd: (event: ReactCompositionEvent<HTMLDivElement>) => void;
}

/** 管理 RDP 画布全部键鼠输入、粘贴按键补发与失焦/卸载全量补松键。 */
export function useRdpInput({
  sessionId,
  active,
  hostRef,
  canvasRef,
  frameSizeRef,
  audioPlayerRef,
  bridgeRef,
  aliveRef,
}: UseRdpInputOptions): RdpInputHandlers {
  const queueRef = useRef<RdpInputEvent[]>([]);
  const flushRafRef = useRef<number | null>(null);
  // 严格 FIFO 串行链：保证 pointerDown → mouseMove → pointerUp 跨异步 IPC 永不乱序。
  const sendChainRef = useRef<Promise<void>>(Promise.resolve());
  const inputWarnedRef = useRef(false);
  const modifierHeldRef = useRef(false);
  const lastMoveAtRef = useRef(0);
  const pressedButtonsRef = useRef<Set<MouseButton>>(new Set());
  const pressedKeysRef = useRef<Set<string>>(new Set());
  const lastPointRef = useRef<RemotePoint | null>(null);
  const pendingDownRef = useRef<{ button: MouseButton; clientX: number; clientY: number } | null>(
    null,
  );
  const pastePendingRef = useRef(false);
  const pasteModifierCodeRef = useRef("ControlLeft");
  const pasteModifierReleasedRef = useRef(false);
  const pasteSuppressVUpRef = useRef(false);
  const heldModifiersRef = useRef<Set<string>>(new Set());

  const dispatchBatch = useCallback(
    (events: RdpInputEvent[]) => {
      if (events.length === 0) return;
      sendChainRef.current = sendChainRef.current
        .then(() => remoteApi.rdpInput(sessionId, events))
        .catch((error: unknown) => {
          if (inputWarnedRef.current) return;
          inputWarnedRef.current = true;
          console.warn("RDP 输入发送失败，后续失败将静默：", error);
        });
    },
    [sessionId],
  );

  const flushNow = useCallback(
    (extra: RdpInputEvent[] = []) => {
      if (flushRafRef.current !== null) {
        window.cancelAnimationFrame(flushRafRef.current);
        flushRafRef.current = null;
      }
      const pending = queueRef.current;
      queueRef.current = [];
      const batch = extra.length === 0 ? pending : [...pending, ...extra];
      if (batch.length === 0) return;
      dispatchBatch(batch);
    },
    [dispatchBatch],
  );

  const scheduleFlush = useCallback(() => {
    if (flushRafRef.current !== null) return;
    flushRafRef.current = window.requestAnimationFrame(() => {
      flushRafRef.current = null;
      if (!aliveRef.current) return;
      flushNow();
    });
  }, [aliveRef, flushNow]);

  const send = useCallback(
    (events: RdpInputEvent[]) => {
      if (!active || events.length === 0) return;
      queueRef.current.push(...events);
      scheduleFlush();
    },
    [active, scheduleFlush],
  );

  // 关键离散事件（鼠标按下/抬起、按键抬起、粘贴）：立即与积压队列一起冲刷，
  // 绝不等下一帧 rAF，避免紧随 releasePointerCapture 而来的 lostpointercapture 抢先打断。
  const sendCritical = useCallback(
    (events: RdpInputEvent[]) => {
      if (events.length === 0) return;
      flushNow(events);
    },
    [flushNow],
  );

  /** 把仍按着的鼠标键与键盘键逐个补发抬起，并重置粘贴状态。 */
  const releaseAllButtons = useCallback(() => {
    pendingDownRef.current = null;
    pastePendingRef.current = false;
    pasteModifierReleasedRef.current = false;
    pasteSuppressVUpRef.current = false;
    heldModifiersRef.current.clear();
    modifierHeldRef.current = false;

    const buttons = Array.from(pressedButtonsRef.current);
    pressedButtonsRef.current.clear();
    const keys = Array.from(pressedKeysRef.current);
    pressedKeysRef.current.clear();

    const releases: RdpInputEvent[] = [];

    if (buttons.length > 0) {
      const point = lastPointRef.current ?? frameCenterPoint(frameSizeRef.current);
      if (point !== null) {
        for (const button of buttons) {
          releases.push({
            kind: "mouseButton",
            button,
            pressed: false,
            x: point.x,
            y: point.y,
          });
        }
      }
    }
    for (const code of keys) {
      releases.push({ kind: "key", code, pressed: false });
    }
    // 绝不丢弃 queueRef 中已入队的事件（例如 pointerUp 刚入队、紧接着 releasePointerCapture 触发 lostpointercapture）；
    // 统一把积压队列与补抬起一并按序发出。
    flushNow(releases);
  }, [flushNow, frameSizeRef]);

  // W14：卸载/切会话清理时先 releaseAllButtons 再取消 rAF 与置 aliveRef=false，
  // 保证补抬起队列不会被提前清空。
  useEffect(() => {
    return () => {
      releaseAllButtons();
      if (flushRafRef.current !== null) {
        window.cancelAnimationFrame(flushRafRef.current);
        flushRafRef.current = null;
      }
    };
  }, [releaseAllButtons]);

  useEffect(() => {
    if (!active) releaseAllButtons();
  }, [active, releaseAllButtons]);

  useEffect(() => {
    const handleBlur = () => releaseAllButtons();
    window.addEventListener("blur", handleBlur);
    return () => window.removeEventListener("blur", handleBlur);
  }, [releaseAllButtons]);

  // 切会话时清空旧输入队列与瞬态标记。
  useEffect(() => {
    queueRef.current = [];
    inputWarnedRef.current = false;
    lastMoveAtRef.current = 0;
    pendingDownRef.current = null;
    lastPointRef.current = null;
    pressedButtonsRef.current.clear();
    pressedKeysRef.current.clear();
    pastePendingRef.current = false;
    pasteModifierReleasedRef.current = false;
    pasteSuppressVUpRef.current = false;
    heldModifiersRef.current.clear();
    modifierHeldRef.current = false;
  }, [sessionId]);

  const toRemotePoint = useCallback(
    (clientX: number, clientY: number): RemotePoint | null => {
      const canvas = canvasRef.current;
      const frame = frameSizeRef.current;
      if (canvas === null || frame === null) return null;
      const rect = canvas.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return null;
      const x = ((clientX - rect.left) * frame.width) / rect.width;
      const y = ((clientY - rect.top) * frame.height) / rect.height;
      return {
        x: Math.min(frame.width - 1, Math.max(0, Math.round(x))),
        y: Math.min(frame.height - 1, Math.max(0, Math.round(y))),
      };
    },
    [canvasRef, frameSizeRef],
  );

  const flushPendingDown = useCallback(() => {
    const pending = pendingDownRef.current;
    if (pending === null) return;
    pendingDownRef.current = null;
    const point = toRemotePoint(pending.clientX, pending.clientY);
    if (point === null) return;
    lastPointRef.current = point;
    pressedButtonsRef.current.add(pending.button);
    queueRef.current.push({
      kind: "mouseButton",
      button: pending.button,
      pressed: true,
      x: point.x,
      y: point.y,
    });
    scheduleFlush();
  }, [scheduleFlush, toRemotePoint]);

  const sendPasteKeys = useCallback(() => {
    const physicalCode = pasteModifierCodeRef.current;
    const physicalIsCtrl = physicalCode === "ControlLeft" || physicalCode === "ControlRight";
    const modifierCode =
      physicalCode === "MetaLeft" || physicalCode === "MetaRight" ? "ControlLeft" : physicalCode;
    const releaseModifier =
      !physicalIsCtrl || pasteModifierReleasedRef.current || !document.hasFocus();
    const events: RdpInputEvent[] = [
      { kind: "key", code: modifierCode, pressed: true },
      { kind: "key", code: "KeyV", pressed: true },
      { kind: "key", code: "KeyV", pressed: false },
    ];
    if (releaseModifier) {
      events.push({ kind: "key", code: modifierCode, pressed: false });
      pressedKeysRef.current.delete(modifierCode);
    } else {
      pressedKeysRef.current.add(modifierCode);
    }
    sendCritical(events);
    pastePendingRef.current = false;
    pasteModifierReleasedRef.current = false;
  }, [sendCritical]);

  const cancelPaste = useCallback(() => {
    const wasPending = pastePendingRef.current;
    const physicalCode = pasteModifierCodeRef.current;
    const wasReleased = pasteModifierReleasedRef.current;
    pastePendingRef.current = false;
    pasteModifierReleasedRef.current = false;
    pasteSuppressVUpRef.current = false;
    if (
      wasPending &&
      wasReleased &&
      (physicalCode === "ControlLeft" || physicalCode === "ControlRight")
    ) {
      pressedKeysRef.current.delete(physicalCode);
      sendCritical([{ kind: "key", code: physicalCode, pressed: false }]);
    }
  }, [sendCritical]);

  // 滚轮事件必须非 passive 注册才能 preventDefault。
  useEffect(() => {
    const host = hostRef.current;
    if (host === null) return;
    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      const point = toRemotePoint(event.clientX, event.clientY);
      if (point === null) return;
      lastPointRef.current = point;
      send([{ kind: "wheel", x: point.x, y: point.y, deltaY: event.deltaY }]);
    };
    host.addEventListener("wheel", handleWheel, { passive: false });
    return () => host.removeEventListener("wheel", handleWheel);
  }, [hostRef, send, toRemotePoint]);

  const handlePointerMove = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    const point = toRemotePoint(event.clientX, event.clientY);
    if (point === null) return;
    lastPointRef.current = point;
    const now = performance.now();
    if (now - lastMoveAtRef.current < MOUSE_MOVE_THROTTLE_MS) return;
    lastMoveAtRef.current = now;
    send([{ kind: "mouseMove", x: point.x, y: point.y }]);
  };

  const handlePointerDown = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    hostRef.current?.focus({ preventScroll: true });
    // 在真实点击手势里唤醒 AudioContext，绕过 WebView2 自动播放策略挂起。
    audioPlayerRef.current?.unlock();
    // 点击（尤其是右键菜单粘贴前）触发轻量同步，确保本地最新文本已通告给远端。
    void bridgeRef.current?.syncLocalClipboard();
    const button = mouseButtonName(event.button);
    if (button === null) return;
    event.preventDefault();
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // 指针已释放时忽略。
    }
    const point = toRemotePoint(event.clientX, event.clientY);
    if (point === null) {
      pendingDownRef.current = { button, clientX: event.clientX, clientY: event.clientY };
      return;
    }
    lastPointRef.current = point;
    pressedButtonsRef.current.add(button);
    sendCritical([{ kind: "mouseButton", button, pressed: true, x: point.x, y: point.y }]);
  };

  const handlePointerUp = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    const button = mouseButtonName(event.button);
    if (button === null) return;
    event.preventDefault();
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    pressedButtonsRef.current.delete(button);
    if (pendingDownRef.current?.button === button) pendingDownRef.current = null;
    const point =
      toRemotePoint(event.clientX, event.clientY) ??
      lastPointRef.current ??
      frameCenterPoint(frameSizeRef.current);
    if (point === null) return;
    lastPointRef.current = point;
    sendCritical([{ kind: "mouseButton", button, pressed: false, x: point.x, y: point.y }]);
  };

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!active) return;
    // 在真实按键手势里唤醒 AudioContext。
    audioPlayerRef.current?.unlock();
    // W8：仅放行真正的 IME 组合态；快捷键（Ctrl+C/V 等）与带物理 code 的非组合键必须直达远端。
    if (
      shouldPassThroughIme({
        isComposing: event.nativeEvent.isComposing,
        key: event.key,
        keyCode: event.keyCode,
        code: event.code,
        ctrlKey: event.ctrlKey,
        metaKey: event.metaKey,
        altKey: event.altKey,
      })
    ) {
      return;
    }
    const code = resolveDomKeyCode(event);
    if (code === "") return;
    if (code === "KeyV" && pasteSuppressVUpRef.current) {
      event.preventDefault();
      return;
    }
    if (isLocalPasteShortcut(event, code)) {
      event.preventDefault();
      const bridge = bridgeRef.current;
      if (bridge === null) return;
      modifierHeldRef.current = true;
      pastePendingRef.current = true;
      pasteModifierReleasedRef.current = false;
      pasteSuppressVUpRef.current = true;
      pasteModifierCodeRef.current = event.ctrlKey
        ? heldModifiersRef.current.has("ControlRight")
          ? "ControlRight"
          : "ControlLeft"
        : heldModifiersRef.current.has("MetaRight")
          ? "MetaRight"
          : "MetaLeft";
      void bridge.requestLocalPaste();
      return;
    }
    event.preventDefault();
    if (isCtrlOrMetaCode(code)) heldModifiersRef.current.add(code);
    // W9：宽限期内重按同一修饰键立即清除 released 标记，避免补发序列误释放。
    if (pastePendingRef.current && code === pasteModifierCodeRef.current) {
      pasteModifierReleasedRef.current = false;
    }
    modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
    pressedKeysRef.current.add(code);
    sendCritical([{ kind: "key", code, pressed: true }]);
  };

  const handleKeyUp = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (
      shouldPassThroughIme({
        isComposing: event.nativeEvent.isComposing,
        key: event.key,
        keyCode: event.keyCode,
        code: event.code,
        ctrlKey: event.ctrlKey,
        metaKey: event.metaKey,
        altKey: event.altKey,
      })
    ) {
      return;
    }
    const code = resolveDomKeyCode(event);
    if (code === "") return;
    if (code === "KeyV" && pasteSuppressVUpRef.current) {
      event.preventDefault();
      pasteSuppressVUpRef.current = false;
      modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
      return;
    }
    if (
      pastePendingRef.current &&
      (code === "ControlLeft" || code === "ControlRight") &&
      code === pasteModifierCodeRef.current
    ) {
      event.preventDefault();
      heldModifiersRef.current.delete(code);
      pasteModifierReleasedRef.current = true;
      modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
      return;
    }
    event.preventDefault();
    if (isCtrlOrMetaCode(code)) heldModifiersRef.current.delete(code);
    pressedKeysRef.current.delete(code);
    modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
    sendCritical([{ kind: "key", code, pressed: false }]);
  };

  const handleCompositionEnd = (event: ReactCompositionEvent<HTMLDivElement>) => {
    if (modifierHeldRef.current) return;
    if (event.data) send([{ kind: "text", text: event.data }]);
  };

  return {
    sendPasteKeys,
    cancelPaste,
    flushPendingDown,
    handlePointerMove,
    handlePointerDown,
    handlePointerUp,
    handlePointerCancel: releaseAllButtons,
    handleLostPointerCapture: releaseAllButtons,
    handleKeyDown,
    handleKeyUp,
    handleCompositionEnd,
  };
}
