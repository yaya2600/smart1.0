// RDP 画面与键鼠输入：后端把脏矩形经 Tauri Channel 推上来，WebGL 只上传变化的那几块；
// 输入事件攒到下一帧批量提交。远端位图光标自绘成 CSS cursor。
// 页面铁律：只经 remoteApi / Tauri command 与后端通信，不出现 fetch / XHR / WebSocket。
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type CompositionEvent as ReactCompositionEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
} from "react";
// 尺寸上报与画面订阅走原生 Tauri invoke：命令名与参数形状和 Rust 侧一一对应。
import { Channel, invoke } from "@tauri-apps/api/core";
import { remoteApi, type PointerView, type RdpInputEvent } from "../../lib/remoteApi";
import { CMD } from "../../lib/commands";
import { parseFrameUpdate } from "./rdp/frameProtocol";
import { createRdpFrameSink, type RdpFrameSink } from "./rdp/rdpRenderer";
import { installClipboardBridge, type ClipboardBridge } from "./rdp/clipboard";
import { createRdpAudioPlayer } from "./rdp/rdpAudio";
import { isAudioMuted, subscribeAudioMuted } from "./rdp/audioMute";

/** 鼠标移动节流（毫秒）：33ms 内只发一次，避免每个像素都触发一次 IPC。 */
const MOUSE_MOVE_THROTTLE_MS = 33;
/**
 * 光标状态轮询间隔（毫秒）。
 *
 * 光标不在画面通道里：它是「覆盖式」的低频状态，单独每 150 ms 问一次就够；
 * 跟画面同频只会让静止桌面也持续打 IPC。
 */
const POINTER_POLL_MS = 150;
/**
 * 帧率徽标刷新间隔（毫秒）。
 * 每满一秒统计一次到达的帧数，与界面其它秒级状态同节奏，不参与渲染决策。
 */
const FPS_WINDOW_MS = 1000;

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

/** 是否是粘贴要用到的物理修饰键（左/右 Ctrl、左/右 Cmd）。 */
function isCtrlOrMetaCode(code: string): boolean {
  return code === "ControlLeft" || code === "ControlRight" || code === "MetaLeft" || code === "MetaRight";
}

/**
 * 是否是「本地剪贴板粘贴」组合键（Ctrl/Cmd + V，且不带 Alt/Shift）。
 *
 * 命中时前端自己读系统剪贴板并推给远端，再补发按键；C/X 不再拦截——
 * 复制、剪切由远端应用执行，内容经 cliprdr 回流到本机系统剪贴板。
 */
function isLocalPasteShortcut(
  event: {
    ctrlKey: boolean;
    metaKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
  },
  code: string,
): boolean {
  if (!event.ctrlKey && !event.metaKey) return false;
  if (event.altKey || event.shiftKey) return false;
  return code === "KeyV";
}

/**
 * 取键盘事件的 DOM code；拿到空串时用 key + location 反推。
 *
 * 为什么要兜底：自动化夹具 / SendInput 注入的按键在 WebView2 里常拿到空
 * `code`（真实键盘正常）。空 code 发到后端只能被丢弃，表现成 Win 键、
 * 部分组合键「按了没反应」。这里按 `KeyboardEvent.location` 区分左右，
 * 映射成后端 `dom_code_to_scancode` 认识的 code。
 */
function resolveDomKeyCode(event: {
  code: string;
  key: string;
  location: number;
}): string {
  if (event.code !== "") return event.code;
  const right = event.location === 2;
  switch (event.key) {
    case "Meta":
    case "OS":
    case "Win":
      return right ? "MetaRight" : "MetaLeft";
    case "Control":
      return right ? "ControlRight" : "ControlLeft";
    case "Shift":
      return right ? "ShiftRight" : "ShiftLeft";
    case "Alt":
      return right ? "AltRight" : "AltLeft";
    case " ":
      return "Space";
    case "Enter":
      return "Enter";
    case "Tab":
      return "Tab";
    case "Escape":
      return "Escape";
    case "Backspace":
      return "Backspace";
    default:
      break;
  }
  if (/^[a-zA-Z]$/u.test(event.key)) return `Key${event.key.toUpperCase()}`;
  if (/^[0-9]$/u.test(event.key)) return `Digit${event.key}`;
  return "";
}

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

/**
 * 剪贴板组合键：交给浏览器发原生 copy / cut / paste 事件，不再转发到远端。
 *
 * 为什么要让路：keydown 上 preventDefault 会连带吃掉浏览器的默认动作，
 * copy / paste 事件根本不会触发；而剪贴板的真实数据只在那些事件里拿得到。
 */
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

/** 协议支持的鼠标键；侧键不转发，避免后端收到未知取值。 */
type MouseButton = "left" | "right" | "middle";

/**
 * 把 MouseEvent.button 的数字映射成协议里的键名。
 * 0=左键、1=中键、2=右键，其余（侧键等）不转发，避免后端收到未知取值。
 */
function mouseButtonName(button: number): MouseButton | null {
  if (button === 0) return "left";
  if (button === 1) return "middle";
  if (button === 2) return "right";
  return null;
}

/**
 * 远端桌面的几何中心。
 *
 * 补发抬起时可能连最后一次坐标都没有（按下后立刻切标签，pointermove 还没跑）。
 * 这时用画面中心兜底：对远端只是一次多余的松手，却能把「永久按下」状态解开。
 */
function frameCenterPoint(frame: FrameSize | null): RemotePoint | null {
  if (frame === null || frame.width <= 0 || frame.height <= 0) return null;
  return { x: Math.floor((frame.width - 1) / 2), y: Math.floor((frame.height - 1) / 2) };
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
  /** 画面渲染器：WebGL2 优先，取不到时回落 2D；画布尺寸与像素都交给它。 */
  const sinkRef = useRef<RdpFrameSink | null>(null);
  /** 已绘制的最大帧序号；通道重发或乱序时靠它去重。 */
  const sequenceRef = useRef(0);
  /** 画面通道订阅失败只告警一次，避免反复刷控制台。 */
  const sinkWarnedRef = useRef(false);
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
  /** 仍处于按下状态、尚未补发抬起的鼠标键。 */
  const pressedButtonsRef = useRef<Set<MouseButton>>(new Set());
  /** 仍处于按下状态、尚未补发抬起的键盘键 code（含 Alt/Ctrl/Shift/Meta/字母键）。 */
  const pressedKeysRef = useRef<Set<string>>(new Set());
  /** 当前标签是否处于前台激活态；供异步剪贴板回调读取最新可见性。 */
  const activeRef = useRef(active);
  activeRef.current = active;
  /** 最近一次指针所在的远端坐标；补发抬起时没有新事件，只能沿用它。 */
  const lastPointRef = useRef<RemotePoint | null>(null);
  /** 首帧未到时按下的键：先记本地坐标，拿到画面尺寸后再补发按下。 */
  const pendingDownRef = useRef<{ button: MouseButton; clientX: number; clientY: number } | null>(
    null,
  );
  /** 最近一个统计窗口内到达的帧数，只喂给帧率徽标。 */
  const frameCountRef = useRef(0);
  /** 剪贴板桥句柄；按键处理里调 requestLocalPaste，不能等 effect 里再建。 */
  const bridgeRef = useRef<ClipboardBridge | null>(null);
  /** Ctrl+V 已拦截、等补发按键的状态；期间物理修饰键抬起要吞掉，不能抢在补发之前送到远端。 */
  const pastePendingRef = useRef(false);
  /** 本次粘贴对应的物理修饰键 code（ControlLeft / ControlRight / MetaLeft / MetaRight）。 */
  const pasteModifierCodeRef = useRef("ControlLeft");
  /** 宽限期内物理修饰键是否已经抬起；抬起后补发序列要自己补一记抬起，把远端状态同步回松开。 */
  const pasteModifierReleasedRef = useRef(false);
  /** V 的 keydown 被本地粘贴接管后，它的 keyup 必须无条件吞掉，否则远端会收到没有按下的抬起。 */
  const pasteSuppressVUpRef = useRef(false);
  /** 当前按住的 Ctrl / Meta 键 code；粘贴补发时据此判断物理按的是左还是右。 */
  const heldModifiersRef = useRef<Set<string>>(new Set());
  const [hasFrame, setHasFrame] = useState(false);
  /** 每秒刷新一次的帧率；null 表示还没统计过。 */
  const [fpsBadge, setFpsBadge] = useState<number | null>(null);

  // 组件卸载后不再排帧，避免把定时器留到 React 树之外；queueRef 由下方 releaseAllButtons 统一排空，
  // 防止卸载清理顺序把待发按下提前清空导致补抬起丢失。
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (flushRafRef.current !== null) {
        window.cancelAnimationFrame(flushRafRef.current);
        flushRafRef.current = null;
      }
    };
  }, []);

  /**
   * 把仍按着的鼠标键与键盘键逐个补发抬起，并重置粘贴状态。
   *
   * ironrdp-input 按「当前按键状态」去重：丢一次抬起，该键就永久停在按下
   * （例如 Alt+Tab 失焦后 AltLeft 永久卡死、或鼠标点不动）。
   * 所以卸载、切会话、切标签、失焦、指针取消都必须主动补齐；这里绕开 `send` 的
   * active 门，直接按会话 id 发，避免切标签后补发被丢弃。
   */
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

    if (buttons.length === 0 && keys.length === 0) {
      queueRef.current = [];
      return;
    }

    const pending = queueRef.current;
    queueRef.current = [];
    const releases: RdpInputEvent[] = [];

    if (buttons.length > 0) {
      // 坐标依次回退：最后指针位置 → 画面中心。两者都没有说明远端桌面还没建立。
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
    if (pending.length === 0 && releases.length === 0) return;
    void remoteApi.rdpInput(sessionId, [...pending, ...releases]).catch(() => {
      // 会话已结束时补发必然失败，不再刷控制台。
    });
  }, [sessionId]);

  // 卸载与切会话：cleanup 捕获的是旧 sessionId 的闭包，正好给旧会话补松键。
  useEffect(() => () => releaseAllButtons(), [releaseAllButtons]);

  // 标签被切走：帧与输入都停了，先补松键，回来才不会粘住。
  useEffect(() => {
    if (active) return;
    releaseAllButtons();
  }, [active, releaseAllButtons]);

  // 窗口失焦：用户可能 Alt+Tab 或拖出窗口后松手，keyup/pointerup 收不到，主动补齐全部键鼠。
  useEffect(() => {
    const handleBlur = () => {
      releaseAllButtons();
    };
    window.addEventListener("blur", handleBlur);
    return () => window.removeEventListener("blur", handleBlur);
  }, [releaseAllButtons]);

  // 切会话等于换了一张远端桌面：旧帧尺寸和旧输入都不能沿用。
  useEffect(() => {
    frameSizeRef.current = null;
    sequenceRef.current = 0;
    sinkWarnedRef.current = false;
    queueRef.current = [];
    inputWarnedRef.current = false;
    lastMoveAtRef.current = 0;
    lastReportedSizeRef.current = null;
    pendingDownRef.current = null;
    lastPointRef.current = null;
    pressedButtonsRef.current.clear();
    pressedKeysRef.current.clear();
    pastePendingRef.current = false;
    pasteModifierReleasedRef.current = false;
    pasteSuppressVUpRef.current = false;
    heldModifiersRef.current.clear();
    modifierHeldRef.current = false;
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
    const frame = frameSizeRef.current;
    if (host === null || frame === null) return;

    const hostWidth = host.clientWidth;
    const hostHeight = host.clientHeight;
    if (hostWidth <= 0 || hostHeight <= 0) return;

    // 容器内等比缩放，至少 1px，避免极端比例下算出 0 宽高。
    const scale = Math.min(hostWidth / frame.width, hostHeight / frame.height);
    const cssWidth = Math.max(1, Math.floor(frame.width * scale));
    const cssHeight = Math.max(1, Math.floor(frame.height * scale));

    // 后备缓冲按 devicePixelRatio 放大与整屏重绘都在渲染器里做：
    // WebGL 会把常驻纹理按新尺寸重新铺一遍，不会出现窗口缩放后黑屏。
    sinkRef.current?.resize(cssWidth, cssHeight);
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
   * 鼠标键 / 键盘抬起专用入队：不判 active。
   *
   * 切标签、失焦时普通输入会被门禁丢掉；只要丢一次抬起，ironrdp-input 就会把该键
   * 永久记为按下，之后所有点击都被去重成 0 条。按下与抬起必须无条件送达。
   */
  const sendCritical = useCallback(
    (events: RdpInputEvent[]) => {
      if (events.length === 0) return;
      queueRef.current.push(...events);
      scheduleFlush();
    },
    [scheduleFlush],
  );

  /**
   * 远端侧执行一次粘贴：Ctrl 按下 → V 按下 → V 抬起 →（必要时）Ctrl 抬起。
   *
   * 为什么自己补 Ctrl：物理 Ctrl 的 keydown 早已发给远端，但用户经常在 200 ms 宽限内就松开，
   * 那一记 keyup 如果先于补发送到，远端看到的是「Ctrl 已松 + 孤立 V」，粘贴不生效。
   * 所以宽限期内的物理修饰键 keyup 会被吞掉，由这里统一补齐。
   *
   * 物理 Ctrl 还按着时只补按下、不补抬起，把抬起留给它自己的 keyup，避免远端提前松开仍在按的键；
   * 物理键已经松开、或窗口已失焦（收不到 keyup）时，补一记抬起收尾。
   * 全程走 sendCritical：切标签也不能把按键序列丢在半截。
   */
  const sendPasteKeys = useCallback(() => {
    const physicalCode = pasteModifierCodeRef.current;
    // 用物理键判断（不是映射后的 modifierCode）：macOS Cmd 映射到 ControlLeft 后，
    // 物理松开 Cmd 不会发 ControlLeft 抬起，所以 Cmd+V 必须恒定补一记 ControlLeft 抬起。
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

  /** 粘贴中途超限/失败/切页签取消时的兜底：归零粘贴状态并释放已被吞掉的物理 Ctrl。 */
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

  // 画面通道：挂一个 Tauri Channel，后端把脏矩形以原始二进制推上来。
  // WebGL 纹理常驻显存，每帧只上传变化的矩形；远端静止时不产生任何 IPC。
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
        // 坏消息或旧序号直接丢：通道只保证整条到达，不保证先后。
        if (update === null || update.sequence <= sequenceRef.current) return;
        sequenceRef.current = update.sequence;

        const size = frameSizeRef.current;
        if (size === null || size.width !== update.width || size.height !== update.height) {
          // 首帧与分辨率变化都要重排：画布 CSS 尺寸依赖远端桌面宽高比。
          frameSizeRef.current = { width: update.width, height: update.height };
          layoutCanvas();
          // 首帧前按下的键一直没发出去（拿不到远端坐标），这里补发；
          // 否则这次点击永远到不了远端，而前端却以为已经按下了。
          const pending = pendingDownRef.current;
          if (pending !== null) {
            pendingDownRef.current = null;
            const point = toRemotePoint(pending.clientX, pending.clientY);
            if (point !== null) {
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
            }
          }
        }
        sink.draw(update);
        frameCountRef.current += 1;
        setHasFrame(true);
      } catch (error: unknown) {
        // 绝不让异常逃出 Channel.onmessage，否则 Tauri 内部序号停转会永久冻住画面通道。
        console.warn("RDP 画面帧处理异常，已跳过本帧：", error);
      }
    };

    void invoke<void>(CMD.remoteRdpAttach, { sessionId, onFrame: channel }).catch(
      (error: unknown) => {
        // 只告警一次：订阅失败通常意味着会话正在退出，重试交给切标签/重连。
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
  }, [sessionId, active, layoutCanvas, toRemotePoint, scheduleFlush]);

  // 声音通道：远端播放的 PCM 经 Tauri Channel 推上来，Web Audio 排队播放。
  // 与画面通道同生命周期；静音只改本地增益，不影响后端解码与调度时钟。
  useEffect(() => {
    if (!active) return;
    const player = createRdpAudioPlayer();
    if (player === null) return;
    let cancelled = false;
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
        // 会话可能正在退出；重试交给切标签/重连，不弹窗。
        if (!cancelled) console.warn("RDP 声音通道订阅失败：", error);
      },
    );

    return () => {
      cancelled = true;
      channel.onmessage = () => {};
      unsubscribe();
      player.dispose();
    };
  }, [sessionId, active]);

  // 剪贴板：本地粘贴推到远端剪贴板再补按键，远端复制经 Channel 写回系统剪贴板。
  // 只在标签前台时接管，切走的标签不动系统剪贴板。
  useEffect(() => {
    if (!active) return;
    let cancelled = false;

    const bridge = installClipboardBridge({
      pushText: (text) => invoke<void>(CMD.remoteRdpClipboardSet, { sessionId, text }),
      pasteKeys: sendPasteKeys,
      onPasteCancel: cancelPaste,
      isActive: () => aliveRef.current && activeRef.current,
      readSystemText: () => invoke<string>(CMD.systemClipboardReadText),
      writeSystemText: (text) => invoke<void>(CMD.systemClipboardWriteText, { text }),
    });
    bridgeRef.current = bridge;

    const channel = new Channel<string>();
    channel.onmessage = (text) => {
      if (cancelled) return;
      try {
        bridge.acceptRemoteText(text);
      } catch (error: unknown) {
        console.warn("RDP 剪贴板回流处理异常：", error);
      }
    };
    void invoke<void>(CMD.remoteRdpClipboardAttach, { sessionId, onText: channel }).catch(
      (error: unknown) => {
        // 会话可能正在退出；重试交给切标签/重连，不弹窗。
        if (!cancelled) console.warn("RDP 剪贴板通道订阅失败：", error);
      },
    );

    return () => {
      cancelled = true;
      channel.onmessage = () => {};
      if (bridgeRef.current === bridge) bridgeRef.current = null;
      bridge.dispose();
    };
  }, [sessionId, active, sendPasteKeys, cancelPaste]);

  // 光标状态单独低频轮询：与画面通道解耦，静止桌面也能更新光标形状。
  useEffect(() => {
    if (!active) return;
    let stopped = false;

    const poll = () => {
      void remoteApi
        .rdpPointer(sessionId)
        .then((pointer) => {
          if (stopped || pointer === null || canvasRef.current === null) return;
          applyPointerCursor(canvasRef.current, pointer);
        })
        .catch(() => {
          // 光标是装饰性状态，取不到就维持上一张，不上报错误。
        });
    };

    poll();
    const timer = window.setInterval(poll, POINTER_POLL_MS);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [sessionId, active, applyPointerCursor]);
  // 滚轮必须非 passive 监听才能 preventDefault，React 的 onWheel 在部分环境会报警。
  // 帧率徽标：切走或没有画面时不显示，统计只在可见时累积。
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
  }, [send, toRemotePoint]);

  const handlePointerMove = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    // 坐标先记：节流可能丢掉这一条，但补松键要用最新位置。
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
    const button = mouseButtonName(event.button);
    if (button === null) return;
    event.preventDefault();
    // 捕获指针：拖出画布后 pointerup 仍会回到 canvas，不会把抬起丢在外面。
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // 指针已释放时个别浏览器会抛错，忽略即可，补松键逻辑仍然有效。
    }
    const point = toRemotePoint(event.clientX, event.clientY);
    // 首帧未到时拿不到远端坐标：先记下本地坐标，首帧到达后补发按下。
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
    // 坐标依次回退：本次位置 → 最后位置 → 画面中心；绝不因取不到坐标丢掉抬起。
    const point =
      toRemotePoint(event.clientX, event.clientY) ??
      lastPointRef.current ??
      frameCenterPoint(frameSizeRef.current);
    if (point === null) return;
    lastPointRef.current = point;
    sendCritical([{ kind: "mouseButton", button, pressed: false, x: point.x, y: point.y }]);
  };

  const handlePointerCancel = () => {
    // 触摸被系统接管或指针丢失：远端不能留任何按下状态。
    releaseAllButtons();
  };

  const handleLostPointerCapture = () => {
    // 捕获被浏览器收回（切窗口、设备拔出）时同样补齐，否则键卡在按下。
    releaseAllButtons();
  };

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    // 注入式输入会让 Chromium 给出空 code：先归一化，空到推不出就吞掉不发给远端。
    const code = resolveDomKeyCode(event);
    if (code === "") {
      event.preventDefault();
      return;
    }
    // 粘贴组合键的 V 仍按住（含松 Ctrl 后的自动重复）：一律吞掉，别把重复 V 打到远端。
    if (code === "KeyV" && pasteSuppressVUpRef.current) {
      event.preventDefault();
      return;
    }
    // Ctrl+V：本地系统剪贴板 → 远端剪贴板 → 补按键；V 本身不发给远端。
    if (isLocalPasteShortcut(event, code)) {
      event.preventDefault();
      const bridge = bridgeRef.current;
      // 桥未挂载时绝不置 pastePendingRef，否则后续 Ctrl keyup 会被永久吞掉。
      if (bridge === null) return;
      modifierHeldRef.current = true;
      pastePendingRef.current = true;
      pasteModifierReleasedRef.current = false;
      pasteSuppressVUpRef.current = true;
      // 记下物理按的是左 Ctrl 还是右 Ctrl（Mac 上是 Cmd）；补发序列按同一个键收尾。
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
    // 抢占浏览器默认行为：Tab、方向键、Ctrl+R 等都要发到远端而不是操作本页。
    event.preventDefault();
    if (isCtrlOrMetaCode(code)) heldModifiersRef.current.add(code);
    // 宽限期内用户再次按下同一个 Ctrl：取消“已松开”标记，避免补发序列误释放刚按下的 Ctrl。
    if (pastePendingRef.current && code === pasteModifierCodeRef.current) {
      pasteModifierReleasedRef.current = false;
    }
    // 同步修饰键状态：Ctrl/Alt/Meta 组合是快捷键，输入法上屏时不能再补 text。
    modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
    pressedKeysRef.current.add(code);
    send([{ kind: "key", code, pressed: true }]);
  };

  const handleKeyUp = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const code = resolveDomKeyCode(event);
    if (code === "") {
      event.preventDefault();
      return;
    }
    // V 的 keydown 被本地粘贴接管：这次抬起无条件吞掉，不论此刻 Ctrl 是否还按着。
    // 条件写成 isLocalPasteShortcut 会漏掉「先松 Ctrl 再松 V」——那时 ctrlKey 已经归零。
    if (code === "KeyV" && pasteSuppressVUpRef.current) {
      event.preventDefault();
      pasteSuppressVUpRef.current = false;
      modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
      return;
    }
    // 宽限期内只吞物理 Ctrl 抬起（不吞 macOS Meta*，否则 MetaLeft/Win 键会永远卡在远端按下态）。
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
    // keyup 上的修饰键标志反映松开后的状态，单独松开 Control 时会归零。
    modifierHeldRef.current = event.ctrlKey || event.altKey || event.metaKey;
    sendCritical([{ kind: "key", code, pressed: false }]);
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
        onPointerMove={handlePointerMove}
        onPointerDown={handlePointerDown}
        onPointerUp={handlePointerUp}
        onPointerCancel={handlePointerCancel}
        onLostPointerCapture={handleLostPointerCapture}
        onContextMenu={(event) => event.preventDefault()}
      />
      {hasFrame && fpsBadge !== null ? (
        <div className="rdp-fps-badge">{fpsBadge} FPS</div>
      ) : null}
      {hasFrame ? null : <div className="rdp-placeholder">等待远端画面…</div>}
    </div>
  );
}
