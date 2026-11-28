// RDP 画面与键鼠输入：远端在动时 33ms 拉一帧 JPEG，静止时退避到 500ms；输入事件攒到下一帧批量提交。
// 远端位图光标自绘成 CSS cursor；页面铁律：只经 remoteApi 的 Tauri command 与后端通信，不出现 fetch / XHR / WebSocket。
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type CompositionEvent as ReactCompositionEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
// 尺寸上报走原生 Tauri invoke：命令名与参数形状和 Rust 侧 remote_rdp_resize 一一对应。
import { invoke } from "@tauri-apps/api/core";
import { remoteApi, type PointerView, type RdpInputEvent } from "../../lib/remoteApi";
import {
  FRAME_POLL_IDLE_START_MS,
  FRAME_POLL_RESUME_MS,
  nextFramePollDelay,
} from "../../lib/framePollSchedule";

/** 鼠标移动节流（毫秒）：33ms 内只发一次，避免每个像素都触发一次 IPC。 */
const MOUSE_MOVE_THROTTLE_MS = 33;
/** 取不到 devicePixelRatio 时的兜底值：1 表示一个 CSS 像素对应一个画布像素。 */
const FALLBACK_DEVICE_PIXEL_RATIO = 1;
/** 默认系统光标；所有无法自绘的情况都回落到它。 */
const CURSOR_DEFAULT = "default";
/** 远端要求隐藏光标时的 CSS 值。 */
const CURSOR_HIDDEN = "none";
/** RGBA 每像素字节数；位图长度校验用。 */
const RGBA_BYTES_PER_PIXEL = 4;
/** FNV-1a 32 位偏移基数；与后端 64 位指纹同源，只用于前端缓存分桶。 */
const FNV_OFFSET_BASIS_32 = 0x811c9dc5;
/** FNV-1a 32 位质数；乘法用 Math.imul 保持 32 位回绕。 */
const FNV_PRIME_32 = 0x01000193;

/**
 * 位图光标的缓存键：尺寸、热点和像素内容共同决定一张光标。
 * 用 FNV-1a 扫一遍 base64，避免把整段大字符串留作键。
 */
function cursorCacheKey(pointer: PointerView): string {
  const base64 = pointer.rgbaBase64 ?? "";
  let hash = FNV_OFFSET_BASIS_32;
  for (let index = 0; index < base64.length; index += 1) {
    hash ^= base64.charCodeAt(index);
    hash = Math.imul(hash, FNV_PRIME_32) >>> 0;
  }
  return `${pointer.width ?? 0}x${pointer.height ?? 0}@${pointer.hotspotX ?? 0},${pointer.hotspotY ?? 0}#${base64.length}#${hash}`;
}

/**
 * 把远端位图光标转成 CSS `cursor` 值（PNG data URL + 热点）。
 *
 * 返回 `null` 表示数据不完整或浏览器解码失败，调用方回落默认光标。
 * 热点超出位图时浏览器会忽略整条规则，所以这里不额外钳位，交给 CSS 校验。
 */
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
  const hotspotX = pointer.hotspotX ?? 0;
  const hotspotY = pointer.hotspotY ?? 0;
  return `url(${url}) ${hotspotX} ${hotspotY}, ${CURSOR_DEFAULT}`;
}

/** 容器尺寸稳定后到上报远端的静默窗口（毫秒）：拖窗时 ResizeObserver 连续回调，等手停下再发一次。 */
const RESIZE_DEBOUNCE_MS = 300;
/** 上报阈值（像素）：任一维变化不超过该值就不重排远端，避免逐像素抖动打满 IPC。 */
const RESIZE_MIN_DELTA_PX = 8;
/** RDP 桌面的宽高对齐倍数：按该倍数向下取整，保证桌面宽高是偶数（协议按偶数对齐）。 */
const RDP_SIZE_ALIGN = 2;
/** 远端桌面单边上限；与后端 MAX_RDP_DIMENSION 保持一致，超限值前端直接不发。 */
const MAX_RDP_DIMENSION = 4096;

/** 已绘制帧的原生像素尺寸；坐标换算与等比缩放都要用它。 */
interface FrameSize {
  width: number;
  height: number;
}

/** 最近一次上报给后端的远端桌面尺寸；8px 阈值比较与去重都靠它。 */
interface ReportedSize {
  width: number;
  height: number;
}

/** 换算后的远端桌面坐标。 */
interface RemotePoint {
  x: number;
  y: number;
}

/**
 * 把 MouseEvent.button 的数字映射成协议里的键名。
 * 0=左键、1=中键、2=右键，其余（侧键等）不转发，避免后端收到未知取值。
 */
function mouseButtonName(button: number): "left" | "right" | "middle" | null {
  if (button === 0) return "left";
  if (button === 1) return "middle";
  if (button === 2) return "right";
  return null;
}

/**
 * 把像素尺寸按 RDP 桌面要求向下对齐到偶数：
 * 奇数宽高会被远端再次钳位，提前对齐可以让本地等比缩放与远端桌面完全一致。
 */
function alignToEven(value: number): number {
  return Math.floor(value / RDP_SIZE_ALIGN) * RDP_SIZE_ALIGN;
}

/**
 * RDP 画面视图。
 * @param sessionId 后端会话 id；变化时清空帧尺寸与待发事件，重新开始取帧
 * @param active 所在标签是否可见；false 时停帧轮询与输入提交
 */
export function RdpCanvas({ sessionId, active = true }: { sessionId: number; active?: boolean }) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  /** 离屏画布：保存最近一帧的原生像素，容器尺寸变化时不用再等后端就能重绘。 */
  const offscreenRef = useRef<HTMLCanvasElement | null>(null);
  /** 最新一帧的原生宽高；为 null 表示还没拿到过画面。 */
  const frameSizeRef = useRef<FrameSize | null>(null);
  /** 待发送的输入事件；按到达顺序攒到下一帧。 */
  const queueRef = useRef<RdpInputEvent[]>([]);
  const flushRafRef = useRef<number | null>(null);
  const inputWarnedRef = useRef(false);
  /** 最近一次键盘事件的修饰键状态；CompositionEvent 本身不带修饰键，组合上屏时靠它判断快捷键。 */
  const modifierHeldRef = useRef(false);
  const lastMoveAtRef = useRef(0);
  const aliveRef = useRef(true);
  /** 最近一次成功上报的远端桌面尺寸；null 表示当前会话还没报过。 */
  const lastReportedSizeRef = useRef<ReportedSize | null>(null);
  /** 上一张位图光标的缓存键（热点 + base64），用于避免每帧重建 PNG。 */
  const cursorKeyRef = useRef<string | null>(null);
  /** 缓存键对应的 CSS cursor 值；null 表示上次构建失败。 */
  const cursorCssRef = useRef<string | null>(null);
  const [hasFrame, setHasFrame] = useState(false);

  // 组件卸载后不再排帧，避免把定时器与队列留到 React 树之外。
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      queueRef.current = [];
      if (flushRafRef.current !== null) {
        window.cancelAnimationFrame(flushRafRef.current);
        flushRafRef.current = null;
      }
    };
  }, []);

  // 切会话等于换了一张远端桌面：旧帧尺寸和旧输入都不能沿用。
  useEffect(() => {
    frameSizeRef.current = null;
    offscreenRef.current = null;
    queueRef.current = [];
    inputWarnedRef.current = false;
    lastMoveAtRef.current = 0;
    lastReportedSizeRef.current = null;
    // 换会话就把系统光标恢复默认并丢掉位图缓存：旧会话可能停在「隐藏」或旧位图，带过去会错位。
    cursorKeyRef.current = null;
    cursorCssRef.current = null;
    if (canvasRef.current !== null) canvasRef.current.style.cursor = CURSOR_DEFAULT;
    setHasFrame(false);
    if (flushRafRef.current !== null) {
      window.cancelAnimationFrame(flushRafRef.current);
      flushRafRef.current = null;
    }
  }, [sessionId]);

  // 切到该标签时把焦点交给画面容器：键盘事件由容器上的 onKeyDown 接管，鼠标点一下才能进远端。
  useEffect(() => {
    if (!active) return;
    hostRef.current?.focus({ preventScroll: true });
  }, [active, sessionId]);

  /**
   * 把后端光标状态落到画布 CSS。
   *
   * - `hidden`：隐藏本地系统光标，远端自己画。
   * - `bitmap`：用「尺寸 + 热点 + RGBA 指纹」做键缓存，命中复用，未命中才解码 PNG。
   * - `default`：恢复系统光标并清空缓存。
   * - `position`：只代表远端指针坐标，不改本地光标。
   */
  const applyPointerCursor = useCallback((canvas: HTMLCanvasElement, pointer: PointerView) => {
    if (pointer.kind === "hidden") {
      canvas.style.cursor = CURSOR_HIDDEN;
      return;
    }
    if (pointer.kind === "bitmap") {
      const key = cursorCacheKey(pointer);
      if (cursorKeyRef.current !== key) {
        cursorKeyRef.current = key;
        cursorCssRef.current = buildCursorCss(pointer);
      }
      canvas.style.cursor = cursorCssRef.current ?? CURSOR_DEFAULT;
      return;
    }
    if (pointer.kind === "default") {
      cursorKeyRef.current = null;
      cursorCssRef.current = null;
      canvas.style.cursor = CURSOR_DEFAULT;
    }
  }, []);

  /**
   * 按「等比缩放撑满容器」排布画布：取帧宽高与容器宽高的最小缩放比，
   * 画布 CSS 尺寸就是缩放后的帧尺寸，剩余空间留给容器背景，画面不拉伸。
   */
  const layoutCanvas = useCallback(() => {
    const host = hostRef.current;
    const canvas = canvasRef.current;
    const frame = frameSizeRef.current;
    if (host === null || canvas === null || frame === null) return;

    const hostWidth = host.clientWidth;
    const hostHeight = host.clientHeight;
    if (hostWidth <= 0 || hostHeight <= 0) return;

    // 容器内等比缩放，至少 1px，避免极端比例下算出 0 宽高。
    const scale = Math.min(hostWidth / frame.width, hostHeight / frame.height);
    const cssWidth = Math.max(1, Math.floor(frame.width * scale));
    const cssHeight = Math.max(1, Math.floor(frame.height * scale));
    canvas.style.width = `${cssWidth}px`;
    canvas.style.height = `${cssHeight}px`;

    // 后备缓冲按 devicePixelRatio 放大，视觉分辨率不因 CSS 缩放而丢。
    const dpr = window.devicePixelRatio || FALLBACK_DEVICE_PIXEL_RATIO;
    const pixelWidth = Math.max(1, Math.round(cssWidth * dpr));
    const pixelHeight = Math.max(1, Math.round(cssHeight * dpr));
    if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
      canvas.width = pixelWidth;
      canvas.height = pixelHeight;
    }

    const offscreen = offscreenRef.current;
    const context = canvas.getContext("2d");
    if (offscreen === null || context === null) return;
    // 从离屏画布重绘，尺寸变化（窗口缩放）时旧画面不会丢。
    context.drawImage(offscreen, 0, 0, canvas.width, canvas.height);
  }, []);

  // 容器尺寸变化：立刻重排画布；静默 300ms 后再把偶数对齐后的容器尺寸上报给远端。
  // 拖窗过程中 ResizeObserver 会连续回调，不防抖会把 IPC 与 RDP 协议往返刷爆。
  useEffect(() => {
    const host = hostRef.current;
    if (host === null) return;

    let timer: number | null = null;

    /** 把当前容器尺寸换算成远端桌面尺寸并提交；变化不足阈值时直接跳过。 */
    const reportSize = () => {
      const width = alignToEven(host.clientWidth);
      const height = alignToEven(host.clientHeight);
      // 容器尚未布局（宽高为 0）或超过单边上限时不发：后端对这两种值一律回 INVALID_ARGS，
      // 提前拦住可以避免每次拖窗都刷一条告警。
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
      void invoke<void>("remote_rdp_resize", { sessionId, width, height }).catch((error: unknown) => {
        // 失败不上 toast：拖窗时连续弹窗会盖住画面；清掉记录让下次尺寸变化重试。
        lastReportedSizeRef.current = null;
        console.warn("RDP 尺寸上报失败，等下次尺寸变化重试：", error);
      });
    };

    const observer = new ResizeObserver(() => {
      // 重排是纯本地绘制，必须立刻做，否则窗口缩放时画面会停在旧尺寸。
      layoutCanvas();
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        timer = null;
        reportSize();
      }, RESIZE_DEBOUNCE_MS);
    });
    observer.observe(host);

    return () => {
      observer.disconnect();
      // 卸载时清掉待触发的上报，避免组件已不在树上还去打 IPC。
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [layoutCanvas, sessionId]);

  /** 把队列里的键鼠事件合并成一次 rdpInput；失败只告警一次，避免刷屏。 */
  const scheduleFlush = useCallback(() => {
    if (flushRafRef.current !== null) return;
    flushRafRef.current = window.requestAnimationFrame(() => {
      flushRafRef.current = null;
      if (!aliveRef.current) return;
      const events = queueRef.current;
      if (events.length === 0) return;
      queueRef.current = [];
      void remoteApi
        .rdpInput(sessionId, events)
        .catch((error: unknown) => {
          if (inputWarnedRef.current) return;
          inputWarnedRef.current = true;
          console.warn("RDP 输入发送失败，后续失败将静默：", error);
        })
        .finally(() => {
          // 发送期间又攒了新事件就再排一帧，保证顺序不丢。
          if (aliveRef.current && queueRef.current.length > 0) scheduleFlush();
        });
    });
  }, [sessionId]);

  /** 入队并安排下一帧发送；active=false 时直接丢弃，切走的标签不再占用 IPC。 */
  const send = useCallback(
    (events: RdpInputEvent[]) => {
      if (!active || events.length === 0) return;
      queueRef.current.push(...events);
      scheduleFlush();
    },
    [active, scheduleFlush],
  );

  /**
   * CSS 像素 → 远端桌面像素。
   * 画布按帧宽高比等比缩放，rect 就是画面实际可见区域，比例即「帧宽 / rect 宽」。
   */
  const toRemotePoint = useCallback((clientX: number, clientY: number): RemotePoint | null => {
    const canvas = canvasRef.current;
    const frame = frameSizeRef.current;
    if (canvas === null || frame === null) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const x = ((clientX - rect.left) * frame.width) / rect.width;
    const y = ((clientY - rect.top) * frame.height) / rect.height;
    // 贴边时可能算出 width / height，钳到最后一像素之内。
    return {
      x: Math.min(frame.width - 1, Math.max(0, Math.round(x))),
      y: Math.min(frame.height - 1, Math.max(0, Math.round(y))),
    };
  }, []);

  // 取帧：同一时刻只放一个请求在飞，慢 IPC 时不会堆叠。
  useEffect(() => {
    if (!active) return;

    let stopped = false;
    let inFlight = false;
    let warned = false;
    /** 下一轮等待时长（毫秒）：由上一轮有没有拿到新帧决定。 */
    let nextDelayMs = FRAME_POLL_IDLE_START_MS;
    /** 页面在后台时为 true：定时器完全停摆，回到前台立刻补一帧。 */
    let paused = document.visibilityState === "hidden";
    let timer: number | null = null;

    const clearTimer = () => {
      if (timer !== null) {
        window.clearTimeout(timer);
        timer = null;
      }
    };

    /**
     * 单次定时器自排队，替换原来的 setInterval。
     * 等待从「上一轮完成」开始算，慢 IPC 时不会积压请求，节奏也能按帧动态调整。
     */
    const scheduleNext = (delayMs: number) => {
      if (stopped || paused) return;
      clearTimer();
      timer = window.setTimeout(() => void tick(), delayMs);
    };

    const tick = async () => {
      if (stopped || inFlight) return;
      inFlight = true;
      // 本轮是否拿到新画面；空 buffer 表示远端静止，用来决定下一轮的等待时长。
      let hasNewFrame = false;
      try {
        const buffer = await remoteApi.frame(sessionId);
        // 光标状态每轮顺手取一次：后端消费式读取，没有新事件时返回 null，代价只有一次 IPC。
        // 同一张位图服务端会重复下发，命中缓存时直接复用 CSS，不重建 PNG。
        const pointer = await remoteApi.rdpPointer(sessionId).catch(() => null);
        if (stopped) return;
        if (pointer !== null && canvasRef.current !== null) {
          applyPointerCursor(canvasRef.current, pointer);
        }
        if (stopped) return;
        // 空 buffer 表示后端暂时没有新帧，不是错误。
        if (buffer.byteLength === 0) return;
        hasNewFrame = true;

        const bitmap = await createImageBitmap(new Blob([buffer], { type: "image/jpeg" }));
        if (stopped) {
          bitmap.close();
          return;
        }
        if (canvasRef.current === null) {
          bitmap.close();
          return;
        }

        // 先把帧按原生尺寸存进离屏画布，再交给排布逻辑等比缩放上屏。
        let offscreen = offscreenRef.current;
        if (offscreen === null) {
          offscreen = document.createElement("canvas");
          offscreenRef.current = offscreen;
        }
        if (offscreen.width !== bitmap.width || offscreen.height !== bitmap.height) {
          offscreen.width = bitmap.width;
          offscreen.height = bitmap.height;
        }
        const offscreenContext = offscreen.getContext("2d");
        if (offscreenContext === null) {
          bitmap.close();
          return;
        }
        offscreenContext.drawImage(bitmap, 0, 0);
        frameSizeRef.current = { width: bitmap.width, height: bitmap.height };
        bitmap.close();

        layoutCanvas();
        warned = false;
        setHasFrame(true);
      } catch (error: unknown) {
        // 网络抖动或解码失败都继续轮询；只在第一次失败时提醒开发者。
        if (!warned) {
          warned = true;
          console.warn("RDP 画面获取失败，继续轮询：", error);
        }
      } finally {
        inFlight = false;
        nextDelayMs = nextFramePollDelay(nextDelayMs, hasNewFrame);
        scheduleNext(nextDelayMs);
      }
    };

    const handleVisibilityChange = () => {
      if (document.visibilityState === "hidden") {
        paused = true;
        clearTimer();
        return;
      }
      if (stopped || !paused) return;
      paused = false;
      // 后台期间画面已经过期，恢复时不等退避，马上补一帧。
      scheduleNext(FRAME_POLL_RESUME_MS);
    };
    document.addEventListener("visibilitychange", handleVisibilityChange);

    // 首帧立即拉，不等定时器。
    scheduleNext(0);

    return () => {
      stopped = true;
      clearTimer();
      document.removeEventListener("visibilitychange", handleVisibilityChange);
    };
  }, [sessionId, active, layoutCanvas]);

  // 滚轮必须非 passive 监听才能 preventDefault，React 的 onWheel 在部分环境会报警。
  useEffect(() => {
    const host = hostRef.current;
    if (host === null) return;

    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      const point = toRemotePoint(event.clientX, event.clientY);
      if (point === null) return;
      send([{ kind: "wheel", x: point.x, y: point.y, deltaY: event.deltaY }]);
    };

    host.addEventListener("wheel", handleWheel, { passive: false });
    return () => host.removeEventListener("wheel", handleWheel);
  }, [send, toRemotePoint]);

  const handleMouseMove = (event: ReactMouseEvent<HTMLCanvasElement>) => {
    const now = performance.now();
    if (now - lastMoveAtRef.current < MOUSE_MOVE_THROTTLE_MS) return;
    lastMoveAtRef.current = now;
    const point = toRemotePoint(event.clientX, event.clientY);
    if (point === null) return;
    send([{ kind: "mouseMove", x: point.x, y: point.y }]);
  };

  const handleMouseButton = (event: ReactMouseEvent<HTMLCanvasElement>, pressed: boolean) => {
    hostRef.current?.focus({ preventScroll: true });
    const button = mouseButtonName(event.button);
    const point = toRemotePoint(event.clientX, event.clientY);
    if (button === null || point === null) return;
    event.preventDefault();
    send([{ kind: "mouseButton", button, pressed, x: point.x, y: point.y }]);
  };

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    // 抢占浏览器默认行为：Tab、方向键、Ctrl+R 等都要发到远端而不是操作本页。
    event.preventDefault();
    // 同步修饰键状态：Ctrl/Alt/Meta 组合是快捷键，输入法上屏时不能再补 text。
    modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
    send([{ kind: "key", code: event.code, pressed: true }]);
  };

  const handleKeyUp = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    event.preventDefault();
    // keyup 上的修饰键标志反映松开后的状态，单独松开 Control 时会归零。
    modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
    send([{ kind: "key", code: event.code, pressed: false }]);
  };

  const handleCompositionEnd = (event: ReactCompositionEvent<HTMLDivElement>) => {
    // 只有输入法上屏才补 text：字母/数字键已由 key 事件覆盖，再发一遍会把一个字打成两个。
    // 按住修饰键时用户意图是快捷键组合，不补 text。
    if (modifierHeldRef.current) return;
    if (event.data) send([{ kind: "text", text: event.data }]);
  };

  return (
    <div
      ref={hostRef}
      className="rdp-canvas-host"
      tabIndex={0}
      role="application"
      aria-label="远程桌面画面"
      onKeyDown={handleKeyDown}
      onKeyUp={handleKeyUp}
      onCompositionEnd={handleCompositionEnd}
    >
      <canvas
        ref={canvasRef}
        className="rdp-canvas"
        onMouseMove={handleMouseMove}
        onMouseDown={(event) => handleMouseButton(event, true)}
        onMouseUp={(event) => handleMouseButton(event, false)}
        onContextMenu={(event) => event.preventDefault()}
      />
      {hasFrame ? null : <div className="rdp-placeholder">等待远端画面…</div>}
    </div>
  );
}
