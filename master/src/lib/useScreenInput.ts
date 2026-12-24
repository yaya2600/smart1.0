//! 2600 输入通道的采集层：把画布上的鼠标与键盘事件转成协议事件并串行下发。
//!
//! 分层：`screenInput.ts` 只负责字节布局，`screenInputKeys.ts` 负责坐标/VK/记账，
//! 本文件把两者接到 DOM 上，并管理「什么时候发、发不出去怎么办、怎么释放」。
//!
//! 三条硬约束：
//! 1. 合批 + 串行：16 ms 内的同类事件合成一批，超 32 条拆批，逐批 await，
//!    绝不并发下发——并发会让目标端收到乱序的按下/抬起，表现为粘键；
//! 2. 不粘键：失焦、页面隐藏、切换目标、关闭控制、卸载都补齐「全部抬起」；
//! 3. 不阻塞页面：单批失败只回调提示，不停流、不抛异常。
import { useCallback, useEffect, useRef } from "react";
import type { RefObject } from "react";
import { sendScreenInput } from "./agentApi";
import {
  chunkInputEvents,
  encodeInputBatch,
  protocolButtonFromDom,
  splitTextEvents,
  type InputEvent,
} from "./screenInput";
import { InputTracker, codeToVk, normalizeCoord, normalizeWheel, releaseAllBatches } from "./screenInputKeys";
import { resolveKeyDown } from "./screenInputIntent";

/** 合批窗口，单位毫秒。8 ms（125 Hz）配合 UDP/KCP 实时直传，兼顾跟手度与低发包量。 */
export const INPUT_FLUSH_INTERVAL_MS = 8;

/** 连续失败时的提示节流，单位毫秒。否则 16 ms 一批会让 toast 刷屏。 */
export const INPUT_ERROR_THROTTLE_MS = 2000;

/** Escape 的 `KeyboardEvent.code`；作为本地急停键，不转发给目标。 */
const ESCAPE_CODE = "Escape";

/** useScreenInput 的入参。 */
export interface ScreenInputParams {
  /** 目标 agent id；空串表示没有可用目标，所有事件丢弃。 */
  agentId: string;
  /** 是否处于控制态；false 时卸载监听并释放残留按键。 */
  enabled: boolean;
  /** 承载画面的 canvas；坐标以它的 CSS 显示框为基准。 */
  canvasRef: RefObject<HTMLCanvasElement>;
  /** 单批下发失败时的回调（已按 INPUT_ERROR_THROTTLE_MS 节流）。 */
  onError: (message: string) => void;
  /** ESC 急停回调：由页面负责把控制态关掉。 */
  onEscape?: () => void;
  /** 控制态按下 Ctrl+V 时触发，供页面把本地剪贴板先同步到目标机。 */
  onBeforePaste?: () => void;
  /** 控制态按下 Ctrl+C 时触发，供页面延迟拉取目标剪贴板回本地。 */
  onAfterCopy?: () => void;
}

/**
 * 屏幕控制 hook：控制态为 true 时接管画布键鼠，false 时保持静默。
 *
 * 事件来源分两处：鼠标绑在 canvas 上（只有画面区域能点），键盘绑在 window 上
 * （控制态下整页键盘都属于目标机，包括 F 键与方向键）。
 */
export function useScreenInput({
  agentId,
  enabled,
  canvasRef,
  onError,
  onEscape,
  onBeforePaste,
  onAfterCopy,
}: ScreenInputParams): void {
  // 按键记账：既是 DOM 去重，也是「全部抬起」的依据
  const trackerRef = useRef<InputTracker>(new InputTracker());
  // 批次序号；只用于日志与调试，按 u32 回绕
  const seqRef = useRef(0);
  // 待发送队列；16 ms 合批窗口内累积
  const queueRef = useRef<InputEvent[]>([]);
  // 合批定时器句柄；null 表示当前没有排队
  const timerRef = useRef<number | null>(null);
  // 串行发送链：每批挂在前一批之后，保证顺序
  const chainRef = useRef<Promise<void>>(Promise.resolve());
  // 输入法组合态：组合中不发送，等 compositionend 一次性发文本
  const composingRef = useRef(false);
  // 最近一次失败提示时刻，用于节流
  const lastErrorAtRef = useRef(0);
  // 事件回调里读取最新值，避免每次 agentId/enabled 变化都重新绑定监听
  const agentIdRef = useRef(agentId);
  const errorRef = useRef(onError);
  const escapeRef = useRef(onEscape);
  const beforePasteRef = useRef(onBeforePaste);
  const afterCopyRef = useRef(onAfterCopy);
  agentIdRef.current = agentId;
  errorRef.current = onError;
  escapeRef.current = onEscape;
  beforePasteRef.current = onBeforePaste;
  afterCopyRef.current = onAfterCopy;

  /** 单批失败提示：节流后交给页面 toast，绝不中断后续批次。 */
  const reportError = useCallback((reason: unknown) => {
    const now = Date.now();
    if (now - lastErrorAtRef.current < INPUT_ERROR_THROTTLE_MS) return;
    lastErrorAtRef.current = now;
    const message = reason instanceof Error ? reason.message : String(reason);
    errorRef.current(`输入注入失败：${message}`);
  }, []);

  /** 把事件按 32 条上限拆批并挂到串行链上。 */
  const enqueueBatches = useCallback(
    (events: readonly InputEvent[]) => {
      for (const chunk of chunkInputEvents(events)) {
        const target = agentIdRef.current;
        if (!target) return;
        const seq = seqRef.current;
        // 先自增再编码：即使编码抛错也不会复用同一个序号
        seqRef.current = (seq + 1) >>> 0;
        const payload = encodeInputBatch(seq, chunk);
        chainRef.current = chainRef.current
          .then(async () => {
            await sendScreenInput(target, payload);
          })
          .catch(reportError);
      }
    },
    [reportError],
  );

  /** 冲刷队列：把当前积压事件一次性编码下发。 */
  const flush = useCallback(() => {
    timerRef.current = null;
    const queued = queueRef.current;
    if (queued.length === 0) return;
    queueRef.current = [];
    enqueueBatches(queued);
  }, [enqueueBatches]);

  /** 登记一条事件并预约冲刷；连续移动只保留最新坐标。 */
  const enqueue = useCallback(
    (event: InputEvent) => {
      const queue = queueRef.current;
      if (event.kind === "move-abs") {
        const last = queue[queue.length - 1];
        if (last !== undefined && last.kind === "move-abs") {
          queue[queue.length - 1] = event;
          if (timerRef.current === null) {
            timerRef.current = window.setTimeout(flush, INPUT_FLUSH_INTERVAL_MS);
          }
          return;
        }
      }
      queue.push(event);
      if (timerRef.current === null) {
        timerRef.current = window.setTimeout(flush, INPUT_FLUSH_INTERVAL_MS);
      }
    },
    [flush],
  );

  /**
   * 释放当前所有按下的键与鼠标按钮。
   *
   * @param targetOverride 指定目标 agent；切换目标时用它把旧目标上的按键抬起，
   *                       缺省用当前 agentId
   */
  const releaseAll = useCallback(
    (targetOverride?: string) => {
      const target = targetOverride ?? agentIdRef.current;
      // 丢弃尚未发出的排队事件：释放之后不能再补发按下
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
      queueRef.current = [];
      if (!target) {
        trackerRef.current.clear();
        return;
      }
      const batches = releaseAllBatches(seqRef.current, trackerRef.current);
      if (batches.length === 0) return;
      const last = batches[batches.length - 1];
      if (last !== undefined) seqRef.current = (last.seq + 1) >>> 0;
      for (const batch of batches) {
        const payload = batch.bytes;
        chainRef.current = chainRef.current
          .then(async () => {
            await sendScreenInput(target, payload);
          })
          .catch(reportError);
      }
    },
    [reportError],
  );

  useEffect(() => {
    const canvas = canvasRef.current;
    // 控制态关闭时没有监听；上一轮的 cleanup 已经补发过抬起事件
    if (!canvas || !enabled) return;

    /** 画布坐标 → 协议归一化坐标；分母用 CSS 显示尺寸，与屏幕分辨率比例一致。 */
    const toProtocolPoint = (clientX: number, clientY: number) => {
      const rect = canvas.getBoundingClientRect();
      return {
        x: normalizeCoord(clientX - rect.left, rect.width),
        y: normalizeCoord(clientY - rect.top, rect.height),
      };
    };

    const onMouseMove = (event: MouseEvent) => {
      const point = toProtocolPoint(event.clientX, event.clientY);
      enqueue({ kind: "move-abs", x: point.x, y: point.y });
    };

    const onMouseDown = (event: MouseEvent) => {
      // 拦截默认行为：避免拖拽选中文本、避免中键触发自动滚动
      event.preventDefault();
      const point = toProtocolPoint(event.clientX, event.clientY);
      enqueue({ kind: "move-abs", x: point.x, y: point.y });
      const button = protocolButtonFromDom(event.button);
      if (button === null) return;
      // 记账去重：同一次按下只发一条
      if (trackerRef.current.buttonDown(button)) {
        enqueue({ kind: "button", button, down: true });
      }
    };

    const onMouseUp = (event: MouseEvent) => {
      event.preventDefault();
      const button = protocolButtonFromDom(event.button);
      if (button === null) return;
      // 只有在本地记录为按下时才发抬起，避免切换目标后补发幽灵事件
      if (trackerRef.current.buttonUp(button)) {
        enqueue({ kind: "button", button, down: false });
      }
    };

    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      const delta = normalizeWheel(event.deltaY);
      if (delta !== 0) enqueue({ kind: "wheel", delta });
    };

    const onContextMenu = (event: MouseEvent) => {
      // 控制态下右键属于目标机，浏览器菜单必须让位
      event.preventDefault();
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.code === ESCAPE_CODE) {
        event.preventDefault();
        // 先释放再通知页面：页面可能在回调里改 enabled，触发 cleanup
        releaseAll();
        escapeRef.current?.();
        return;
      }
      // 输入法组合中或系统重复事件：不发送
      if (composingRef.current || event.isComposing || event.repeat) return;
      const intent = resolveKeyDown(event);
      if (intent === null) return;
      event.preventDefault();
      if (intent.kind === "text") {
        for (const item of splitTextEvents(intent.text)) enqueue(item);
        return;
      }
      // 记账去重：按住不放的重复 keydown 已经在上面的 repeat 分支挡掉，
      // 这里再挡一次「先按左 Shift 再按右 Shift」之类不会误判
      if (event.ctrlKey && !event.altKey && !event.metaKey) {
        if (event.code === "KeyV") {
          beforePasteRef.current?.();
        } else if (event.code === "KeyC") {
          afterCopyRef.current?.();
        }
      }
      if (trackerRef.current.keyDown(intent.vk)) {
        enqueue({ kind: "key", vk: intent.vk, down: true });
      }
    };

    const onKeyUp = (event: KeyboardEvent) => {
      // 文本事件没有记录 VK，keyUp 返回 false，自然不会发多余抬起
      const vk = codeToVk(event.code);
      if (vk === null) return;
      if (trackerRef.current.keyUp(vk)) {
        enqueue({ kind: "key", vk, down: false });
      }
    };

    const onCompositionStart = () => {
      composingRef.current = true;
    };

    const onCompositionEnd = (event: CompositionEvent) => {
      composingRef.current = false;
      if (!event.data) return;
      // 一次性发送整段上屏文本，中文/日文都走这条路径
      for (const item of splitTextEvents(event.data)) enqueue(item);
    };

    const onBlur = () => {
      // 浏览器失焦后收不到 keyup，必须主动全释放
      releaseAll();
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === "hidden") releaseAll();
    };

    canvas.addEventListener("mousemove", onMouseMove);
    canvas.addEventListener("mousedown", onMouseDown);
    canvas.addEventListener("mouseup", onMouseUp);
    canvas.addEventListener("wheel", onWheel, { passive: false });
    canvas.addEventListener("contextmenu", onContextMenu);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("compositionstart", onCompositionStart);
    window.addEventListener("compositionend", onCompositionEnd);
    window.addEventListener("blur", onBlur);
    document.addEventListener("visibilitychange", onVisibilityChange);

    return () => {
      canvas.removeEventListener("mousemove", onMouseMove);
      canvas.removeEventListener("mousedown", onMouseDown);
      canvas.removeEventListener("mouseup", onMouseUp);
      canvas.removeEventListener("wheel", onWheel);
      canvas.removeEventListener("contextmenu", onContextMenu);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("compositionstart", onCompositionStart);
      window.removeEventListener("compositionend", onCompositionEnd);
      window.removeEventListener("blur", onBlur);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      composingRef.current = false;
      // 关闭控制 / 卸载：把还按着的键全部抬起，杜绝目标端粘键
      releaseAll();
    };
  }, [canvasRef, enabled, enqueue, releaseAll]);

  // 切换目标：旧目标上的按下键必须在旧连接上释放，不能带到新目标
  const previousAgentRef = useRef(agentId);
  useEffect(() => {
    const previous = previousAgentRef.current;
    if (previous === agentId) return;
    previousAgentRef.current = agentId;
    releaseAll(previous);
  }, [agentId, releaseAll]);
}
