//! 屏幕流 hook：Tauri 回环代理 + WebSocket + WebCodecs 解码。
//!
//! 为什么不让浏览器直连 teamserver：
//! 1. WebView2 的 `new WebSocket()` 不能设置自定义请求头，API key 传不过去；
//! 2. teamserver 用自签证书，浏览器无法跳过证书校验。
//! 因此由 master（Rust）在本机 `127.0.0.1:0` 开一次性端口做搬运，
//! 浏览器只连明文 ws://127.0.0.1:{port}/，由 Rust 侧完成 TLS + 认证。
//!
//! 帧协议（见 docs/SCREEN-STREAM-PROTOCOL.md）：
//! - 文本帧：`meta`（流参数）、`error`（拒绝原因）；
//! - 二进制帧：首字节标志位 + H.264 Annex-B 负载，bit0=1 表示关键帧。
//!
//! 刻意不用「每帧一个 Tauri 事件」：事件走 JSON 序列化，1080p 每秒 30 帧
//! 会把主线程压垮；二进制 WebSocket 是零序列化的。
import { useCallback, useEffect, useRef, useState } from "react";
import { tauriInvoke } from "./apiClient";
import { ScreenDecoder } from "./screenDecoder";
import type { DecodeAcceleration, KeyframeRequestReason } from "./screenDecoder";
import { ScreenRenderGate } from "./screenRenderGate";

/** 屏幕流连接状态。 */
export type ScreenStreamStatus =
  | "idle" // 未选择 agent
  | "connecting" // 正在打开回环代理 / 等待 teamserver 握手
  | "streaming" // 已收到至少一帧
  | "error" // 失败，error 字段是原因
  | "closed"; // 被对方正常关闭

/** 帧首字节里表示关键帧的位（与服务端 SCREEN_FRAME_FLAG_KEYFRAME 一致）。 */
const KEYFRAME_FLAG_MASK = 0x01;

/** 帧头默认字节数：阶段 1a 固定 1 字节。meta 里会下发实际值，这里只是兜底。 */
const DEFAULT_FRAME_PREFIX_BYTES = 1;

/** 打开回环代理 + 建立 WebSocket 的总超时，单位毫秒。 */
const OPEN_TIMEOUT_MS = 15000;

/** 首帧超时，单位毫秒。超时说明 agent 没有推流（多半是会话休眠或编码器未启动）。 */
const FIRST_FRAME_TIMEOUT_MS = 20000;

/** 统计窗口，单位毫秒。每秒汇总一次，避免每帧都触发 React 重渲染。 */
const STATS_WINDOW_MS = 1000;

/** WebSocket 关闭码 4401：首帧认证失败或令牌过期（与服务端一致）。 */
const CLOSE_CODE_UNAUTHORIZED = 4401;

/** WebSocket 关闭码 4402：首帧被服务端判定为协议错误。 */
const CLOSE_CODE_PROTOCOL_ERROR = 4402;

/** 屏幕流实时统计。 */
export interface ScreenStats {
  /** 累计收到的帧数。 */
  frames: number;
  /** 累计收到的字节数（含帧头）。 */
  bytes: number;
  /** 最近一秒的解码帧率。 */
  fps: number;
  /** 最近一秒的码率，单位 kbit/s。 */
  bitrateKbps: number;
  /** 从点击到首帧上屏的耗时，单位毫秒；未收到帧时为 null。 */
  firstFrameMs: number | null;
  /** 因渲染冻结（上一帧未上屏）而丢弃的帧数；这些帧仍计入 frames。 */
  droppedFrames: number;
  /** 进入冻结状态的次数；一次连续冻结只计一次。 */
  frozenEpisodes: number;
}

/** 统计初值：切换 agent 时复位。 */
const EMPTY_STATS: ScreenStats = {
  frames: 0,
  bytes: 0,
  fps: 0,
  bitrateKbps: 0,
  firstFrameMs: null,
  droppedFrames: 0,
  frozenEpisodes: 0,
};

/** hook 返回值。 */
export interface UseScreenStreamResult {
  /** 当前连接状态。 */
  status: ScreenStreamStatus;
  /** 当前解码路径：hardware = 已请求硬解，auto = 硬解不可用的自动降级。 */
  decodeAcceleration: DecodeAcceleration | null;
  /** 失败原因；无错误时为 null。 */
  error: string | null;
  /** 解码器实际使用的 codec 字符串（如 `avc1.640028`）；未配置时 null。 */
  codec: string | null;
  /** 实时统计。 */
  stats: ScreenStats;
  /** 重连：关闭当前连接并重新走一遍打开流程。 */
  restart: () => void;
  /**
   * 主动向上游请求一个关键帧（IDR）。
   *
   * @param reason 请求原因，默认 `idr`；会原样写进 `request_keyframe` 消息
   */
  requestKeyframe: (reason?: KeyframeRequestReason) => void;
}

/** Tauri `screen_ws_open` 的返回结构（与 Rust 侧 rename_all = "camelCase" 对齐）。 */
interface ScreenProxyEndpoint {
  /** 浏览器应连接的 `ws://127.0.0.1:{port}/` 端口。 */
  port: number;
}

/**
 * 订阅指定 agent 的屏幕流。
 *
 * @param agentId 目标 agent id；空串表示不订阅
 * @param onFrame 解出一帧时回调；**调用方负责 `frame.close()`**，否则显存泄漏
 */
export function useScreenStream(
  agentId: string,
  onFrame: (frame: VideoFrame) => void,
): UseScreenStreamResult {
  const [status, setStatus] = useState<ScreenStreamStatus>("idle");
  const [error, setError] = useState<string | null>(null);
  const [codec, setCodec] = useState<string | null>(null);
  const [decodeAcceleration, setDecodeAcceleration] = useState<DecodeAcceleration | null>(null);
  const [stats, setStats] = useState<ScreenStats>(EMPTY_STATS);
  // 自增一次就重跑连接 effect，实现「重连」而不需要额外的状态机
  const [restartToken, setRestartToken] = useState(0);

  // 回调放进 ref：页面每次渲染都会传新函数，直接进依赖会让连接反复重建
  const onFrameRef = useRef(onFrame);
  useEffect(() => {
    onFrameRef.current = onFrame;
  });

  // 当前连接的关键帧请求发送器：连接未建立或已断开时保持 null。
  const keyframeSenderRef = useRef<((reason: KeyframeRequestReason) => void) | null>(null);
  /** 页面手动请求关键帧；默认 `idr`，用于丢包/花屏后的手工恢复。 */
  const requestKeyframe = useCallback((reason: KeyframeRequestReason = "idr") => {
    keyframeSenderRef.current?.(reason);
  }, []);

  useEffect(() => {
    if (!agentId) {
      setStatus("idle");
      setError(null);
      setCodec(null);
      setDecodeAcceleration(null);
      setStats(EMPTY_STATS);
      return;
    }

    // disposed 在 cleanup 里置位：所有异步回调先查它，防止旧连接污染新状态
    let disposed = false;
    let socket: WebSocket | null = null;
    let decoder: ScreenDecoder | null = null;
    let openTimer: ReturnType<typeof setTimeout> | undefined;
    let firstFrameTimer: ReturnType<typeof setTimeout> | undefined;
    // 渲染门控：一次连接一个实例，重连时连同统计一起重建。
    const gate = new ScreenRenderGate();
    // 已放行帧的票据队列：解码输出不携带提交序号，只能按提交顺序先进先出。
    const pendingTickets: number[] = [];

    // 统计用的可变累加器：高频写入，不走 React 状态
    const startedAt = performance.now();
    let framePrefixBytes = DEFAULT_FRAME_PREFIX_BYTES;
    let totalFrames = 0;
    let totalBytes = 0;
    let windowFrames = 0;
    let windowBytes = 0;
    let windowStart = startedAt;
    let firstFrameMs: number | null = null;

    setStatus("connecting");
    setError(null);
    setCodec(null);
    setDecodeAcceleration(null);
    setStats(EMPTY_STATS);

    /** 把累计值算成每秒指标并推给界面。 */
    const publishStats = () => {
      const now = performance.now();
      const elapsed = now - windowStart;
      if (elapsed < STATS_WINDOW_MS) return;
      const gateStats = gate.stats;
      setStats({
        frames: totalFrames,
        bytes: totalBytes,
        fps: Math.round((windowFrames * 1000) / elapsed),
        bitrateKbps: Math.round((windowBytes * 8) / elapsed),
        firstFrameMs,
        droppedFrames: gateStats.droppedFrames,
        frozenEpisodes: gateStats.frozenEpisodes,
      });
      windowStart = now;
      windowFrames = 0;
      windowBytes = 0;
    };

    /**
     * 向上游请求关键帧。
     *
     * 连接未就绪时直接丢弃：请求只是「尽快恢复画面」的提示，不值得为它排队。
     * 阶段 1a 的 teamserver 会记录日志但不主动触发编码器关键帧，属已知限制。
     */
    const sendKeyframeRequest = (reason: KeyframeRequestReason) => {
      const ws = socket;
      if (!ws || ws.readyState !== WebSocket.OPEN) return;
      try {
        ws.send(JSON.stringify({ type: "request_keyframe", reason }));
      } catch {
        // 发送失败由 onclose 统一处理，这里不覆盖已有错误文案。
      }
    };

    /** 处理一个二进制屏幕帧。 */
    const handleBinary = (buffer: ArrayBuffer) => {
      if (buffer.byteLength <= framePrefixBytes) return;
      const view = new Uint8Array(buffer);
      const keyframe = (view[0]! & KEYFRAME_FLAG_MASK) !== 0;
      // subarray 是零拷贝视图，WebCodecs 会直接读这块内存
      const payload = view.subarray(framePrefixBytes);

      // 统计对每个到达的帧计数（包括随后被门控丢弃的帧）：
      // 这样才能看出「上游真实入流」与「实际解码/上屏」之间的差距。
      totalFrames += 1;
      totalBytes += buffer.byteLength;
      windowFrames += 1;
      windowBytes += buffer.byteLength;

      const activeDecoder = decoder;
      if (!activeDecoder) {
        publishStats();
        return;
      }

      // 提交解码前先过门控：上一帧还在途时，delta 帧不排队，直接丢。
      const previousGateState = gate.state;
      const decision = gate.beginFrame(keyframe);
      if (!decision.admit) {
        // 只在「刚进入冻结」的那一帧请求关键帧，避免控制面被刷爆。
        if (decision.requestKeyframe) sendKeyframeRequest("render-freeze");
        publishStats();
        return;
      }
      const ticket = decision.ticket;

      // 关键帧穿透在途帧或从冻结恢复：旧参考链已不可用，
      // 先 reset 丢弃旧解码器排队块，再按新关键帧重新 configure。
      if (keyframe && previousGateState !== "idle") {
        activeDecoder.reset("render-freeze");
        // 旧代帧不会再触发 output，对应的票据必须一起清掉，否则会错位。
        pendingTickets.length = 0;
      }

      // 关键帧里带 SPS：解码器出错重建后，靠下一个关键帧自动恢复。
      if (keyframe) {
        if (!activeDecoder.configureFromKeyframe(payload)) {
          gate.frameDropped(ticket);
          publishStats();
          return;
        }
        // configure 成功后才把实际 codec / 解码路径上报给界面，避免显示假值
        const nextCodec = activeDecoder.codecString;
        setCodec((previous) => (previous === nextCodec ? previous : nextCodec));
        const nextAcceleration = activeDecoder.decodeAcceleration;
        setDecodeAcceleration((previous) =>
          previous === nextAcceleration ? previous : nextAcceleration,
        );
      }

      // decode 返回 false 表示未配置或提交失败：立即释放门控，
      // 否则这张票据永远等不到 output，画面会永久冻结。
      if (!activeDecoder.decode(payload, keyframe)) {
        gate.frameDropped(ticket);
        publishStats();
        return;
      }
      pendingTickets.push(ticket);
      publishStats();
    };

    /** 处理一条文本帧：meta 或 error。 */
    const handleText = (text: string) => {
      let parsed: unknown;
      try {
        parsed = JSON.parse(text);
      } catch {
        // 协议之外的文本直接忽略，不影响码流
        return;
      }
      const message = parsed as {
        type?: unknown;
        frame_prefix_bytes?: unknown;
        error?: unknown;
        message?: unknown;
      };
      if (message.type === "meta") {
        // 帧头长度以服务端下发为准，避免以后加字段时前端写死
        if (typeof message.frame_prefix_bytes === "number" && message.frame_prefix_bytes >= 1) {
          framePrefixBytes = message.frame_prefix_bytes;
        }
        return;
      }
      if (message.type === "error") {
        const code = typeof message.error === "string" ? message.error : null;
        const detail = typeof message.message === "string" ? message.message : "屏幕流被拒绝";
        setError(code ? `${detail}（${code}）` : detail);
        setStatus("error");
      }
    };

    /** 把失败原因写进状态，并停掉仍在等待的定时器。 */
    const fail = (reason: string) => {
      setError(reason);
      setStatus("error");
      if (openTimer !== undefined) clearTimeout(openTimer);
      if (firstFrameTimer !== undefined) clearTimeout(firstFrameTimer);
    };

    void (async () => {
      let port: number;
      try {
        const endpoint = await tauriInvoke<ScreenProxyEndpoint>("screen_ws_open", { agentId });
        port = endpoint.port;
      } catch (reason) {
        if (disposed) return;
        fail(
          `无法打开屏幕回环代理：${reason instanceof Error ? reason.message : String(reason)}`,
        );
        return;
      }
      if (disposed) return;

      let ws: WebSocket;
      try {
        ws = new WebSocket(`ws://127.0.0.1:${port}/`);
      } catch (reason) {
        fail(`无法连接本机屏幕代理：${reason instanceof Error ? reason.message : String(reason)}`);
        return;
      }
      socket = ws;
      // 默认是 blob，拿不到同步的 byteLength / subarray，必须显式改
      ws.binaryType = "arraybuffer";

      // 代理连上游 + 首帧认证 + 订阅都可能卡住，用总超时兜底
      openTimer = setTimeout(() => {
        if (disposed) return;
        fail("连接屏幕流超时（15 秒内没有建立）");
        try {
          ws.close();
        } catch {
          // 已经关闭时忽略
        }
      }, OPEN_TIMEOUT_MS);

      ws.onopen = () => {
        if (disposed) return;
        if (openTimer !== undefined) {
          clearTimeout(openTimer);
          openTimer = undefined;
        }
        // 解码器只在首个关键帧到达时配置；这里先准备好实例。
        decoder = new ScreenDecoder(
          (frame) => {
            if (disposed) {
              // 已断开：没有页面接手，必须在这里释放，避免显存泄漏。
              frame.close();
              return;
            }
            // 解码输出不带提交序号：按先提交先输出的顺序取票据。
            const ticket = pendingTickets.shift();
            // 真正解出一帧才算「上屏」，首帧耗时与状态都在这里落定。
            if (firstFrameMs === null) {
              firstFrameMs = Math.round(performance.now() - startedAt);
              if (firstFrameTimer !== undefined) {
                clearTimeout(firstFrameTimer);
                firstFrameTimer = undefined;
              }
            }
            // 首帧超时或解码报错后，只要又解出一帧就说明链路已经恢复。
            // 必须同时清掉错误文案：否则画面已经动了，「屏幕流中断」还在
            // 画面上挂着，操作员会误判成流仍然是死的。
            setError(null);
            setStatus("streaming");
            let delivered = true;
            try {
              // 页面负责 close()；这里只负责转交
              onFrameRef.current(frame);
            } catch {
              // 页面绘制异常不能让门控永久挂起：按丢帧释放票据。
              delivered = false;
            }
            if (ticket === undefined) return;
            if (delivered) {
              gate.frameRendered(ticket);
            } else {
              gate.frameDropped(ticket);
            }
          },
          (message) => {
            if (disposed) return;
            // 解码器报错意味着参考链已断：门控切冻结，等关键帧恢复。
            gate.invalidate();
            setError(message);
            setStatus("error");
          },
          undefined,
          (reason) => {
            if (disposed) return;
            // 解码器已重置代数：旧代排队帧不会再回调，
            // 清空票据并释放门控，防止 pending 永久挂起。
            pendingTickets.length = 0;
            gate.invalidate();
            sendKeyframeRequest(reason);
          },
        );
        // 允许页面按钮通过 ref 触发关键帧请求；断开时清空。
        keyframeSenderRef.current = sendKeyframeRequest;
        // 阶段 1a 的 teamserver 接受但不处理该请求；发出去是为后续 UDP 通道保留语义
        sendKeyframeRequest("idr");
        firstFrameTimer = setTimeout(() => {
          if (disposed || firstFrameMs !== null) return;
          fail("20 秒内没有收到任何屏幕帧：会话可能处于休眠，或目标编码器尚未启动");
        }, FIRST_FRAME_TIMEOUT_MS);
      };

      ws.onmessage = (event: MessageEvent<string | ArrayBuffer>) => {
        if (disposed) return;
        if (typeof event.data === "string") {
          handleText(event.data);
          return;
        }
        handleBinary(event.data);
      };

      ws.onerror = () => {
        if (disposed) return;
        // onerror 不带原因，真正的信息在随后的 onclose；这里只标记不覆盖
        setError((previous) => previous ?? "屏幕流连接发生错误");
      };

      ws.onclose = (event: CloseEvent) => {
        if (disposed) return;
        decoder?.close();
        decoder = null;
        keyframeSenderRef.current = null;
        pendingTickets.length = 0;
        gate.reset();
        if (openTimer !== undefined) {
          clearTimeout(openTimer);
          openTimer = undefined;
        }
        if (firstFrameTimer !== undefined) {
          clearTimeout(firstFrameTimer);
          firstFrameTimer = undefined;
        }
        if (event.code === CLOSE_CODE_UNAUTHORIZED) {
          setError((previous) => previous ?? "屏幕流认证失败：API key 无效或已过期");
          setStatus("error");
          return;
        }
        if (event.code === CLOSE_CODE_PROTOCOL_ERROR) {
          setError((previous) => previous ?? "屏幕流协议错误：首帧被 teamserver 拒绝");
          setStatus("error");
          return;
        }
        // 已经因为错误而关闭的，保留原始原因，不要被「正常关闭」覆盖
        setStatus((previous) => (previous === "error" ? "error" : "closed"));
      };
    })();

    return () => {
      disposed = true;
      if (openTimer !== undefined) clearTimeout(openTimer);
      if (firstFrameTimer !== undefined) clearTimeout(firstFrameTimer);
      decoder?.close();
      decoder = null;
      keyframeSenderRef.current = null;
      pendingTickets.length = 0;
      if (socket) {
        socket.onopen = null;
        socket.onmessage = null;
        socket.onerror = null;
        socket.onclose = null;
        try {
          // 浏览器 Close 帧由 Rust 代理翻译成 teamserver 的 {"type":"close"}
          socket.close();
        } catch {
          // 已经关闭时忽略
        }
      }
    };
  }, [agentId, restartToken]);

  const restart = useCallback(() => setRestartToken((value) => value + 1), []);

  return { status, error, codec, decodeAcceleration, stats, restart, requestKeyframe };
}
