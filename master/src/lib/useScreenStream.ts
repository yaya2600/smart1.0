//! 屏幕流 hook：Tauri Channel 实时帧推送 + WebCodecs 解码（WP-1.4 去除 33ms 轮询）。
//!
//! 帧格式：`[1 字节 flags][H.264 Annex-B 负载]`，flags 的 bit0 = 关键帧。
//! 后端 `FrameSink` 使用单槽 `watch` 实时推送最新帧：消费端慢时自然只拿最新一帧、
//! 不积压延迟；无订阅者时零推送开销。
import { useCallback, useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { CMD, screenKeyframe, screenStats } from "./commands";
import { ScreenDecoder } from "./screenDecoder";
import type { DecodeAcceleration, KeyframeRequestReason } from "./screenDecoder";
import { ScreenRenderGate } from "./screenRenderGate";

/** 屏幕流连接状态。 */
export type ScreenStreamStatus =
  | "idle" // 未选择 agent
  | "connecting" // 等待第一帧
  | "streaming" // 已解出至少一帧
  | "error" // 失败，error 字段是原因
  | "closed"; // 流已结束（保留给既有调用方）

/** 帧首字节里表示关键帧的位（与 Rust 侧 screen 模块的线上帧格式一致）。 */
const KEYFRAME_FLAG_MASK = 0x01;

/** 帧首字节 bit1：Agent 侧使用硬件编码器（GPU MFT）。 */
const ENCODER_HARDWARE_FLAG_MASK = 0x02;

/** 帧首字节 bit2：Agent 侧使用软件编码器（CPU MFT）。 */
const ENCODER_SOFTWARE_FLAG_MASK = 0x04;

/** Agent 侧编码器后端路径：硬件 / 软件 / 未知（老版本 Agent 未上报）。 */
export type EncodeBackendMode = "hardware" | "software" | null;

/** 帧头字节数：线上帧固定 1 字节，解析时直接跳过。 */
const DEFAULT_FRAME_PREFIX_BYTES = 1;

/** 首帧超时，单位毫秒。超时说明 agent 没有推流（多半是会话休眠或编码器未启动）。 */
const FIRST_FRAME_TIMEOUT_MS = 20000;

/** 统计窗口，单位毫秒。每秒汇总一次，避免每帧都触发 React 重渲染。 */
const STATS_WINDOW_MS = 1000;

/** UDP 遥测（RTT / 显示器数量）轮询周期，单位毫秒。 */
const UDP_METRICS_POLL_MS = 2000;

/** 后端 `screen_stats` 返回的屏幕 UDP 通道实时遥测。 */
export interface ScreenUdpMetrics {
  /** 当前是否已建立活跃的 UDP 屏幕通道。 */
  udpActive: boolean;
  /** KCP 测得的平滑往返时延（毫秒）；尚未采到样本或未走 UDP 时为 null。 */
  rttMs: number | null;
  /** UDP 通道累计因重组超时丢弃的帧数。 */
  framesDropped: number;
  /** FEC 纠删码成功救回的帧数。 */
  fecRecoveries: number;
  /** 发出的 NACK 重传请求次数。 */
  nacksSent: number;
  /** 目标机当前检测到的显示器总数（至少为 1）。 */
  monitorCount: number;
  /** 目标机当前正在采集的显示器下标（0=屏1，1=屏2...）。 */
  activeMonitor: number;
}

/**
 * WebCodecs 硬件解码允许并发在途的帧数上限。
 *
 * 60 fps（16.7 ms/帧）下硬解管线天然需要 2~4 帧流水线深度；
 * 设为 4 既可避免误判冻结、不打断参考链，又把最大排队延迟封顶在 ~66 ms。
 */
const DECODE_PIPELINE_MAX_IN_FLIGHT = 4;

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
  /** 当前实际解码画面宽度（像素）；尚未出帧时为 null。 */
  width: number | null;
  /** 当前实际解码画面高度（像素）；尚未出帧时为 null。 */
  height: number | null;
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
  width: null,
  height: null,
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
  /** Agent 侧编码器后端（硬件 / 软件 / 未知）。 */
  encoderMode: EncodeBackendMode;
  /** 实时统计。 */
  stats: ScreenStats;
  /** UDP 实时遥测（RTT / FEC / 多屏数量）；未建链或尚未拉取时为 null。 */
  udpMetrics: ScreenUdpMetrics | null;
  /** 重连：停掉当前轮询，重新请求关键帧并恢复拉取。 */
  restart: () => void;
  /**
   * 主动向上游请求一个关键帧（IDR）。
   *
   * @param reason 仅前端语义保留：丢包、花屏、冻结恢复的原因不进入命令层，`screen_keyframe` 只接受 `agentId`。
   */
  requestKeyframe: (reason?: KeyframeRequestReason) => void;
}

/**
 * 把 Tauri IPC 的二进制返回值统一成字节视图。
 *
 * 正常路径是 `ArrayBuffer`（`Response::new(Vec<u8>)` 走 raw 通道）；
 * 这里额外兼容 `Uint8Array` 与其它 TypedArray，避免 Tauri 版本差异导致
 * 整条链路静默丢弃所有帧。
 */
function toBytes(value: unknown): Uint8Array | null {
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  return null;
}

/** 把异常转成可读文案。 */
function describeReason(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason);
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
  const [encoderMode, setEncoderMode] = useState<EncodeBackendMode>(null);
  const [decodeAcceleration, setDecodeAcceleration] = useState<DecodeAcceleration | null>(null);
  const [stats, setStats] = useState<ScreenStats>(EMPTY_STATS);
  const [udpMetrics, setUdpMetrics] = useState<ScreenUdpMetrics | null>(null);
  // 自增一次就重跑连接 effect，实现「重连」而不需要额外的状态机
  const [restartToken, setRestartToken] = useState(0);

  // 回调放进 ref：页面每次渲染都会传新函数，直接进依赖会让轮询反复重建
  const onFrameRef = useRef(onFrame);
  useEffect(() => {
    onFrameRef.current = onFrame;
  });

  /** 页面手动请求关键帧；默认 `idr`，用于丢包/花屏后的手工恢复。 */
  const requestKeyframe = useCallback(
    (_reason: KeyframeRequestReason = "idr") => {
      if (!agentId) return;
      // 失败只影响「尽快恢复画面」的时延，不改变当前状态；由下一帧自然恢复。
      // 原因只保留在前端语义：`screen_keyframe` 命令只接受 agentId。
      void screenKeyframe({ agentId }).catch(() => {});
    },
    [agentId],
  );

  useEffect(() => {
    if (!agentId) {
      setStatus("idle");
      setError(null);
      setCodec(null);
      setEncoderMode(null);
      setDecodeAcceleration(null);
      setStats(EMPTY_STATS);
      setUdpMetrics(null);
      return;
    }

    // disposed 在 cleanup 里置位：所有异步回调先查它，防止旧推送污染新状态
    let disposed = false;
    let firstFrameTimer: ReturnType<typeof setTimeout> | undefined;
    // 渲染门控：一次订阅一个实例，重连时连同统计一起重建；允许 4 帧硬解流水线深度。
    const gate = new ScreenRenderGate(undefined, DECODE_PIPELINE_MAX_IN_FLIGHT);
    // 已放行帧的票据队列：解码输出不携带提交序号，只能按提交顺序先进先出。
    const pendingTickets: number[] = [];

    // 统计用的可变累加器：高频写入，不走 React 状态
    const startedAt = performance.now();
    // 帧头长度与关键帧掩码在单机部署里固定，不再随 meta 变化。
    const framePrefixBytes = DEFAULT_FRAME_PREFIX_BYTES;
    const keyframeFlagMask = KEYFRAME_FLAG_MASK;
    let totalFrames = 0;
    let totalBytes = 0;
    let windowFrames = 0;
    let windowBytes = 0;
    let windowStart = startedAt;
    let firstFrameMs: number | null = null;
    let decodedWidth: number | null = null;
    let decodedHeight: number | null = null;
    /** 最近一次拉帧失败的原因；仅用于首帧超时文案，不直接上屏。 */
    let lastFetchError: string | null = null;

    setStatus("connecting");
    setError(null);
    setCodec(null);
    setEncoderMode(null);
    setDecodeAcceleration(null);
    setStats(EMPTY_STATS);
    setUdpMetrics(null);

    const pollUdpMetrics = () => {
      void screenStats<ScreenUdpMetrics>(agentId)
        .then((metrics) => {
          if (disposed || !metrics) return;
          setUdpMetrics(metrics);
        })
        .catch(() => {
          // 遥测查询是只读旁路，失败不打断主画面。
        });
    };
    pollUdpMetrics();
    const udpMetricsTimer = setInterval(pollUdpMetrics, UDP_METRICS_POLL_MS);

    /** 把累计值算成每秒指标并推给界面。 */
    const publishStats = (force = false) => {
      const now = performance.now();
      const elapsed = now - windowStart;
      if (!force && elapsed < STATS_WINDOW_MS) return;
      const gateStats = gate.stats;
      const safeElapsed = Math.max(elapsed, 1);
      setStats({
        frames: totalFrames,
        bytes: totalBytes,
        fps: Math.round((windowFrames * 1000) / safeElapsed),
        bitrateKbps: Math.round((windowBytes * 8) / safeElapsed),
        firstFrameMs,
        droppedFrames: gateStats.droppedFrames,
        frozenEpisodes: gateStats.frozenEpisodes,
        width: decodedWidth,
        height: decodedHeight,
      });
      if (elapsed >= STATS_WINDOW_MS) {
        windowStart = now;
        windowFrames = 0;
        windowBytes = 0;
      }
    };

    /** 请求 Rust 侧登记一次关键帧；失败静默，不影响主链路。 */
    const sendKeyframeRequest = (_reason: KeyframeRequestReason) => {
      void screenKeyframe({ agentId }).catch(() => {});
    };

    /** 解码器实例：**必须**在轮询开始前建好，否则首帧到达时无处投递被丢弃。 */
    const decoder = new ScreenDecoder(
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
        // 记录当前实际解码分辨率（切 720p/1080p/原画或多屏时立即反映到底部状态栏）。
        const nextWidth = frame.displayWidth || frame.codedWidth || null;
        const nextHeight = frame.displayHeight || frame.codedHeight || null;
        if (nextWidth !== decodedWidth || nextHeight !== decodedHeight) {
          decodedWidth = nextWidth;
          decodedHeight = nextHeight;
          publishStats(true);
        }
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

    /** 把失败原因写进状态，并停掉仍在等待的定时器。 */
    const fail = (reason: string) => {
      setError(reason);
      setStatus("error");
      if (firstFrameTimer !== undefined) {
        clearTimeout(firstFrameTimer);
        firstFrameTimer = undefined;
      }
    };

    /** 处理一帧原始字节（含 1 字节 flags 前缀）。 */
    const handleFrame = (buffer: Uint8Array) => {
      if (buffer.byteLength <= framePrefixBytes) return;
      const flagsByte = buffer[0]!;
      const keyframe = (flagsByte & keyframeFlagMask) !== 0;
      const nextEncoderMode: EncodeBackendMode =
        (flagsByte & ENCODER_HARDWARE_FLAG_MASK) !== 0
          ? "hardware"
          : (flagsByte & ENCODER_SOFTWARE_FLAG_MASK) !== 0
            ? "software"
            : null;
      if (nextEncoderMode !== null) {
        setEncoderMode((previous) => (previous === nextEncoderMode ? previous : nextEncoderMode));
      }
      // subarray 是零拷贝视图，WebCodecs 会直接读这块内存
      const payload = buffer.subarray(framePrefixBytes);

      // 统计对每个到达的帧计数（包括随后被门控丢弃的帧）：
      // 这样才能看出「上游真实入流」与「实际解码/上屏」之间的差距。
      totalFrames += 1;
      totalBytes += buffer.byteLength;
      windowFrames += 1;
      windowBytes += buffer.byteLength;

      // 提交解码前先过门控：上一帧还在途时，delta 帧不排队，直接丢。
      const previousGateState = gate.state;
      // 只有在从冻结恢复、或在途队列已满被关键帧强制穿透时才重置解码器；
      // 正常流水线中有 1~2 帧在途的常规 GOP 关键帧直接顺着解码器喂入，避免每 5 秒重置闪断。
      const previousInFlight = gate.inFlightCount;
      const decision = gate.beginFrame(keyframe);
      if (!decision.admit) {
        // 只在「刚进入冻结」的那一帧请求关键帧，避免控制面被刷爆。
        if (decision.requestKeyframe) sendKeyframeRequest("render-freeze");
        publishStats();
        return;
      }
      const ticket = decision.ticket;

      if (keyframe && (previousGateState === "frozen" || previousInFlight >= DECODE_PIPELINE_MAX_IN_FLIGHT)) {
        decoder.reset("render-freeze");
        // 旧代帧不会再触发 output，对应的票据必须一起清掉，否则会错位。
        pendingTickets.length = 0;
      }

      // 关键帧里带 SPS：解码器出错重建后，靠下一个关键帧自动恢复。
      if (keyframe) {
        if (!decoder.configureFromKeyframe(payload)) {
          gate.frameDropped(ticket);
          publishStats();
          return;
        }
        // configure 成功后才把实际 codec / 解码路径上报给界面，避免显示假值
        const nextCodec = decoder.codecString;
        setCodec((previous) => (previous === nextCodec ? previous : nextCodec));
        const nextAcceleration = decoder.decodeAcceleration;
        setDecodeAcceleration((previous) => (previous === nextAcceleration ? previous : nextAcceleration));
      }

      // decode 返回 false 表示未配置或提交失败：立即释放门控，
      // 否则这张票据永远等不到 output，画面会永久冻结。
      if (!decoder.decode(payload, keyframe)) {
        gate.frameDropped(ticket);
        publishStats();
        return;
      }
      pendingTickets.push(ticket);
      publishStats();
    };

    // 首帧计时：从零开始，收到任何一帧（含无法解码的）都不算首帧。
    firstFrameTimer = setTimeout(() => {
      if (disposed || firstFrameMs !== null) return;
      const detail = lastFetchError
        ? `推送通道订阅失败：${lastFetchError}`
        : "会话可能处于休眠，或目标编码器尚未启动";
      fail(`20 秒内没有收到任何屏幕帧：${detail}`);
    }, FIRST_FRAME_TIMEOUT_MS);

    // 先请求关键帧，再挂接 Tauri Channel 实时推送通道（零 33ms 轮询）。
    sendKeyframeRequest("idr");
    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (raw) => {
      if (disposed) return;
      try {
        const bytes = toBytes(raw);
        if (bytes && bytes.byteLength > 0) {
          handleFrame(bytes);
        }
      } catch (reason: unknown) {
        // 绝不让异常逃出 Channel.onmessage，避免卡死通道序号。
        console.warn("Agent 屏幕帧处理异常，已跳过本帧：", reason);
      }
    };

    void invoke<void>(CMD.screenStreamAttach, { agentId, onFrame: channel }).catch((reason: unknown) => {
      if (disposed) return;
      lastFetchError = describeReason(reason);
      fail(`屏幕流推送通道订阅失败：${lastFetchError}`);
    });

    return () => {
      disposed = true;
      channel.onmessage = () => {};
      if (firstFrameTimer !== undefined) clearTimeout(firstFrameTimer);
      clearInterval(udpMetricsTimer);
      decoder.close();
      pendingTickets.length = 0;
    };
  }, [agentId, restartToken]);

  const restart = useCallback(() => setRestartToken((value) => value + 1), []);

  return { status, error, codec, encoderMode, decodeAcceleration, stats, udpMetrics, restart, requestKeyframe };
}
