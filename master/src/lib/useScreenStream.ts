//! 屏幕流 hook：拉取式帧搬运 + WebCodecs 解码。
//!
//! 为什么不让浏览器直连 teamserver：
//! 1. teamserver 没有 CORS 响应头，浏览器 fetch 会被预检拦截；
//! 2. teamserver 用自签证书，浏览器无法通过证书校验。
//! 因此由 master（Rust）里的 `screen_frame` 命令代为取帧，前端只处理字节。
//!
//! 传输模型（P4 起）：**拉取**，不是推流。前端每 33ms 调一次
//! `screen_frame`，Rust 侧返回「快照槽里的最新一帧」；没有帧时返回空数组。
//! 好处是消费端慢只会看到旧帧，不会积压延迟；没人看的时候链路完全静默。
//!
//! 帧格式：`[1 字节 flags][H.264 Annex-B 负载]`，flags 的 bit0 = 关键帧。
//! 帧长与标志位从 `/api/v1/screen/{id}/meta` 取，取不到就用默认值。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson, apiSendJson, tauriInvoke } from "./apiClient";
import { ScreenDecoder } from "./screenDecoder";
import type { DecodeAcceleration, KeyframeRequestReason } from "./screenDecoder";
import { ScreenRenderGate } from "./screenRenderGate";

/** 屏幕流连接状态。 */
export type ScreenStreamStatus =
  | "idle" // 未选择 agent
  | "connecting" // 正在拉取参数 / 等待第一帧
  | "streaming" // 已解出至少一帧
  | "error" // 失败，error 字段是原因
  | "closed"; // 流已结束（拉取模型下不再出现，保留给既有调用方）

/** 帧首字节里表示关键帧的位（与 teamserver SCREEN_FRAME_KEYFRAME_FLAG 一致）。 */
const KEYFRAME_FLAG_MASK = 0x01;

/** 帧头默认字节数：当前固定 1 字节。meta 里会下发实际值，这里只是兜底。 */
const DEFAULT_FRAME_PREFIX_BYTES = 1;

/** 首帧超时，单位毫秒。超时说明 agent 没有推流（多半是会话休眠或编码器未启动）。 */
const FIRST_FRAME_TIMEOUT_MS = 20000;

/** 统计窗口，单位毫秒。每秒汇总一次，避免每帧都触发 React 重渲染。 */
const STATS_WINDOW_MS = 1000;

/** 稳态拉取间隔，单位毫秒。33ms ≈ 30 帧/秒，与采集端帧率对齐。 */
const POLL_INTERVAL_MS = 33;

/** 连续空帧后的降频间隔，单位毫秒。空闲时把无谓请求降到约 7 次/秒。 */
const POLL_INTERVAL_IDLE_MS = 150;

/** 拉帧报错后的退避间隔，单位毫秒。不把单次网络抖动判成整条流失败。 */
const POLL_INTERVAL_ERROR_MS = 1000;

/** 连续多少次空帧后进入降频。10 次 ≈ 330ms，足够覆盖一次正常出帧间隔。 */
const IDLE_BACKOFF_AFTER = 10;

/** 每收到多少帧刷新一次 meta。150 帧 ≈ 5 秒，用来跟随服务端参数变化。 */
const META_REFRESH_EVERY = 150;

/** `/api/v1/screen/{id}/meta` 的响应结构（只关心用得到的字段）。 */
interface ScreenMeta {
  /** 码流编码格式，当前固定 `h264`。 */
  codec?: string;
  /** 封装格式，当前固定 `annexb`。 */
  format?: string;
  /** 每帧前缀字节数。 */
  frame_prefix_bytes?: number;
  /** 关键帧标志位掩码。 */
  keyframe_flag?: number;
  /** 快照槽里是否已有完整帧。 */
  has_frame?: boolean;
}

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
  /** 重连：停掉当前轮询并重新走一遍参数拉取。 */
  restart: () => void;
  /**
   * 主动向上游请求一个关键帧（IDR）。
   *
   * @param reason 请求原因，默认 `idr`；会随请求体发给 teamserver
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
  const [decodeAcceleration, setDecodeAcceleration] = useState<DecodeAcceleration | null>(null);
  const [stats, setStats] = useState<ScreenStats>(EMPTY_STATS);
  // 自增一次就重跑连接 effect，实现「重连」而不需要额外的状态机
  const [restartToken, setRestartToken] = useState(0);

  // 回调放进 ref：页面每次渲染都会传新函数，直接进依赖会让轮询反复重建
  const onFrameRef = useRef(onFrame);
  useEffect(() => {
    onFrameRef.current = onFrame;
  });

  /** 页面手动请求关键帧；默认 `idr`，用于丢包/花屏后的手工恢复。 */
  const requestKeyframe = useCallback((reason: KeyframeRequestReason = "idr") => {
    if (!agentId) return;
    // 失败只影响「尽快恢复画面」的时延，不改变当前状态；由下一帧自然恢复。
    void apiSendJson("POST", `/api/v1/screen/${encodeURIComponent(agentId)}/keyframe`, {
      reason,
    }).catch(() => {});
  }, [agentId]);

  useEffect(() => {
    if (!agentId) {
      setStatus("idle");
      setError(null);
      setCodec(null);
      setDecodeAcceleration(null);
      setStats(EMPTY_STATS);
      return;
    }

    // disposed 在 cleanup 里置位：所有异步回调先查它，防止旧轮询污染新状态
    let disposed = false;
    /** 当前这一轮轮询的定时器句柄；串行 setTimeout 保证慢帧不会堆叠。 */
    let pollTimer: ReturnType<typeof setTimeout> | undefined;
    let firstFrameTimer: ReturnType<typeof setTimeout> | undefined;
    // 渲染门控：一次订阅一个实例，重连时连同统计一起重建。
    const gate = new ScreenRenderGate();
    // 已放行帧的票据队列：解码输出不携带提交序号，只能按提交顺序先进先出。
    const pendingTickets: number[] = [];

    // 统计用的可变累加器：高频写入，不走 React 状态
    const startedAt = performance.now();
    let framePrefixBytes = DEFAULT_FRAME_PREFIX_BYTES;
    let keyframeFlagMask = KEYFRAME_FLAG_MASK;
    let totalFrames = 0;
    let totalBytes = 0;
    let windowFrames = 0;
    let windowBytes = 0;
    let windowStart = startedAt;
    let firstFrameMs: number | null = null;
    /** 最近一次拉帧失败的原因；仅用于首帧超时文案，不直接上屏。 */
    let lastFetchError: string | null = null;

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

    /** 请求 teamserver 尽快产出一个关键帧；失败静默，不影响主链路。 */
    const sendKeyframeRequest = (reason: KeyframeRequestReason) => {
      void apiSendJson("POST", `/api/v1/screen/${encodeURIComponent(agentId)}/keyframe`, {
        reason,
      }).catch(() => {});
    };

    /** 刷新 meta：帧头长度与关键帧掩码以服务端下发为准。 */
    const refreshMeta = async () => {
      try {
        const meta = await apiGetJson<ScreenMeta>(
          `/api/v1/screen/${encodeURIComponent(agentId)}/meta`,
        );
        if (disposed) return;
        if (typeof meta.frame_prefix_bytes === "number" && meta.frame_prefix_bytes >= 1) {
          framePrefixBytes = meta.frame_prefix_bytes;
        }
        if (typeof meta.keyframe_flag === "number" && meta.keyframe_flag > 0) {
          keyframeFlagMask = meta.keyframe_flag;
        }
      } catch {
        // 参数拿不到就用默认值继续：帧格式在单机部署里是固定的。
      }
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
      const keyframe = (buffer[0]! & keyframeFlagMask) !== 0;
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
        setDecodeAcceleration((previous) =>
          previous === nextAcceleration ? previous : nextAcceleration,
        );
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

    /** 安排下一次拉取。用 setTimeout 串联而不是 setInterval：慢帧不会堆叠。 */
    const schedule = (delayMs: number, next: () => void) => {
      if (disposed) return;
      pollTimer = setTimeout(next, delayMs);
    };

    // 首帧计时：从零开始，收到任何一帧（含无法解码的）都不算首帧。
    firstFrameTimer = setTimeout(() => {
      if (disposed || firstFrameMs !== null) return;
      const detail = lastFetchError ? `最近一次拉取失败：${lastFetchError}` : "会话可能处于休眠，或目标编码器尚未启动";
      fail(`20 秒内没有收到任何屏幕帧：${detail}`);
    }, FIRST_FRAME_TIMEOUT_MS);

    void (async () => {
      // 先取一次参数并请求关键帧；两者失败都不致命，拉帧循环照跑。
      await refreshMeta();
      if (disposed) return;
      sendKeyframeRequest("idr");

      let emptyStreak = 0;
      let receivedFrames = 0;

      const tick = async () => {
        if (disposed) return;

        let bytes: Uint8Array | null = null;
        try {
          bytes = toBytes(await tauriInvoke<unknown>("screen_frame", { agentId }));
          lastFetchError = null;
        } catch (reason) {
          if (disposed) return;
          // 单次拉取失败按退避重试；首帧超时会带上这条原因一次性说明。
          lastFetchError = describeReason(reason);
          schedule(POLL_INTERVAL_ERROR_MS, () => void tick());
          return;
        }
        if (disposed) return;

        // 空字节 = teamserver 204：快照槽里还没有完整帧。
        if (!bytes || bytes.byteLength === 0) {
          emptyStreak += 1;
          const interval =
            emptyStreak >= IDLE_BACKOFF_AFTER ? POLL_INTERVAL_IDLE_MS : POLL_INTERVAL_MS;
          schedule(interval, () => void tick());
          return;
        }

        emptyStreak = 0;
        receivedFrames += 1;
        handleFrame(bytes);

        // 定期跟随服务端参数；不计入统计，失败自动回落默认值。
        if (receivedFrames % META_REFRESH_EVERY === 0) {
          void refreshMeta();
        }
        schedule(POLL_INTERVAL_MS, () => void tick());
      };

      void tick();
    })();

    return () => {
      disposed = true;
      if (pollTimer !== undefined) clearTimeout(pollTimer);
      if (firstFrameTimer !== undefined) clearTimeout(firstFrameTimer);
      decoder.close();
      pendingTickets.length = 0;
    };
  }, [agentId, restartToken]);

  const restart = useCallback(() => setRestartToken((value) => value + 1), []);

  return { status, error, codec, decodeAcceleration, stats, restart, requestKeyframe };
}
