//! H.264 Annex-B → WebCodecs 解码封装。
//!
//! 为什么不能把 codec 字符串写死：S7 实测两条编码路径的 profile 不同——
//! AMD 硬件编码器输出 High Profile（profile_idc=100），Media Foundation
//! 软件 MFT 输出 Main Profile（77）。VideoDecoder.configure 的 codec 必须
//! 与码流 SPS 匹配，否则会直接抛 NotSupportedError。
//!
//! 因此首个关键帧到达时先解析 SPS，按 `avc1.PPCCLL` 规则拼出 codec 字符串，
//! 再 configure。Annex-B 模式不给 description，SPS/PPS 本来就在码流里。

/** H.264 NAL 单元类型：序列参数集（SPS）。 */
const H264_NAL_TYPE_SPS = 7;

/** SPS 中 profile_idc 相对 NAL 起始的偏移（NAL 头之后第 1 字节）。 */
const SPS_PROFILE_OFFSET = 1;

/** SPS 中 constraint flags 的偏移。 */
const SPS_CONSTRAINT_OFFSET = 2;

/** SPS 中 level_idc 的偏移。 */
const SPS_LEVEL_OFFSET = 3;

/** 拼出 `avc1.PPCCLL` 需要的 SPS 前缀长度（NAL 头 + 3 个字段）。 */
const SPS_CODEC_FIELDS_LEN = 4;

/** 解码时间戳的单调递增步长（微秒）。
 *
 * WebCodecs 只要求 timestamp 单调递增，不需要与真实采集时钟对齐；
 * 用 1/60 秒的步长既能表达 60fps，也不会让数值增长过快。
 */
const DECODE_TIMESTAMP_STEP_US = 16_667;

/**
 * 从 Annex-B 码流里找 SPS，并拼出 WebCodecs 的 `avc1.PPCCLL` 字符串。
 *
 * 找不到 SPS 或字段越界时返回 null，调用方应继续等待下一个关键帧。
 *
 * @param data 一个完整访问单元（Annex-B，可能含多个 NAL）
 */
export function buildAvcCodecString(data: Uint8Array): string | null {
  const sps = findFirstSps(data);
  if (!sps) return null;
  const profile = sps[SPS_PROFILE_OFFSET];
  const constraint = sps[SPS_CONSTRAINT_OFFSET];
  const level = sps[SPS_LEVEL_OFFSET];
  if (profile === undefined || constraint === undefined || level === undefined) {
    return null;
  }
  // 三位都是字节，补足两位十六进制，避免 0x0A 被写成 "a"。
  const hex = (value: number) => value.toString(16).padStart(2, "0");
  return `avc1.${hex(profile)}${hex(constraint)}${hex(level)}`;
}

/** H.264 常见 profile_idc 数值到可读档位名的映射表（ISO/IEC 14496-10）。 */
const AVC_PROFILE_NAMES: Record<number, string> = {
  0x42: "Baseline",
  0x4d: "Main",
  0x58: "Extended",
  0x64: "High",
  0x6e: "High 10",
  0x7a: "High 4:2:2",
  0xf4: "High 4:4:4",
};

/**
 * 把 WebCodecs 的 `avc1.PPCCLL` 字符串转成用户一眼能看懂的 H.264 描述。
 *
 * 例如：`avc1.640032` → `H.264 High@5.0`、`avc1.4d401e` → `H.264 Main@3.0`；
 * 非 AVC 格式原样返回，未配置时返回 `--`。
 */
export function formatCodecLabel(codec: string | null): string {
  if (!codec) return "--";
  const match = /^avc1\.([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(codec.trim());
  if (!match) return codec;
  const profileIdc = Number.parseInt(match[1], 16);
  const levelIdc = Number.parseInt(match[3], 16);
  const profileName = AVC_PROFILE_NAMES[profileIdc] ?? `P${profileIdc}`;
  const levelText =
    Number.isFinite(levelIdc) && levelIdc > 0 ? `@${(levelIdc / 10).toFixed(1)}` : "";
  return `H.264 ${profileName}${levelText}`;
}

/**
 * 返回第一个 SPS 的字节视图（从 NAL 头开始，不含起始码）。
 *
 * Annex-B 的起始码有两种：`00 00 01` 与 `00 00 00 01`；真实码流里两种
 * 都可能出现，必须都识别。
 */
function findFirstSps(data: Uint8Array): Uint8Array | null {
  let index = 0;
  while (index + 3 <= data.length) {
    const startCodeLength = startCodeAt(data, index);
    if (startCodeLength === 0) {
      index += 1;
      continue;
    }
    const nalStart = index + startCodeLength;
    if (nalStart >= data.length) return null;
    const nalType = data[nalStart]! & 0x1f;
    if (nalType === H264_NAL_TYPE_SPS) {
      // 至少要容下 NAL 头 + profile/constraint/level 三个字段。
      if (nalStart + SPS_CODEC_FIELDS_LEN > data.length) return null;
      return data.subarray(nalStart, nalStart + SPS_CODEC_FIELDS_LEN);
    }
    index = nalStart;
  }
  return null;
}

/**
 * 判断 `index` 处是否起始码；返回起始码长度（3 或 4），不是则返回 0。
 */
function startCodeAt(data: Uint8Array, index: number): number {
  if (data[index] === 0 && data[index + 1] === 0) {
    if (data[index + 2] === 1) return 3;
    if (data[index + 2] === 0 && data[index + 3] === 1) return 4;
  }
  return 0;
}

/** 解码器对外暴露的错误回调签名。 */
export type DecoderErrorHandler = (message: string) => void;

/** 解码器解码出一帧后的回调。 */
export type DecodedFrameHandler = (frame: VideoFrame) => void;

/**
 * 向上游请求关键帧的原因。
 *
 * - `nack`：传输层发现丢包（UDP 层或拉帧链路）；
 * - `idr`：常规 IDR 请求（首帧、手工触发、重连）；
 * - `recovery`：解码器报错或 SPS 缺失，需要重建参考链；
 * - `resolution`：画面尺寸变化，旧配置无法继续解码；
 * - `codec-change`：SPS 的 profile/level 变化，必须重新 configure；
 * - `render-freeze`：渲染层积压/冻结，主动丢弃 delta 帧后补关键帧。
 */
export type KeyframeRequestReason =
  "nack" | "idr" | "recovery" | "resolution" | "codec-change" | "render-freeze";

/** 关键帧请求回调签名；实现方负责把请求转成上游控制消息。 */
export type KeyframeRequestHandler = (reason: KeyframeRequestReason) => void;

/**
 * 解码加速路径。
 *
 * - `hardware`：已明确要求浏览器使用硬件解码器；
 * - `auto`：硬解不可用（配置被拒或运行时报错），降级为「由浏览器自选」。
 */
export type DecodeAcceleration = "hardware" | "auto";

/**
 * 构造 WebCodecs 解码器的工厂。
 *
 * 生产环境直接用全局 `VideoDecoder`；前端单测在 Node 里跑，没有 WebCodecs，
 * 因此允许注入假实现来验证「先硬解、失败再降级」的配置顺序。
 */
export type VideoDecoderFactory = (init: VideoDecoderInit) => VideoDecoder;

/** WebCodecs 的硬件加速偏好：明确要求硬件解码。 */
const ACCELERATION_PREFER_HARDWARE = "prefer-hardware" as const;

/** WebCodecs 的硬件加速偏好：不指定，由浏览器自选（有硬解通常仍走硬解）。 */
const ACCELERATION_NO_PREFERENCE = "no-preference" as const;

/**
 * 发送端统一使用的色彩空间：BT.709 矩阵/原色/传输函数，有限范围（16–235）。
 *
 * 对应 specter 侧 Nv12Converter 的 `DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709`
 * 与 MF 输入类型的 BT.709/16-235 声明。部分硬件编码器不在 SPS VUI 里写色彩
 * 信息，WebCodecs 解码器会退回 BT.601 解释，导致饱和度与色相偏差；在 configure
 * 时显式声明可让 VideoFrame 的 colorSpace 与发送端一致，WebGL/2D 渲染按正确
 * 矩阵转换。
 */
const SCREEN_COLOR_SPACE = {
  primaries: "bt709",
  transfer: "bt709",
  matrix: "bt709",
  fullRange: false,
} as const satisfies VideoColorSpaceInit;

/** 默认解码器工厂：Tauri 的 WebView2（Chromium 内核）里就是全局构造函数。 */
function defaultDecoderFactory(init: VideoDecoderInit): VideoDecoder {
  return new VideoDecoder(init);
}

/** 把未知异常转成可读文案；DOMException 也走 `instanceof Error`。 */
function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * 单个屏幕流的 H.264 解码器。
 *
 * 生命周期：首个关键帧调用 {@link configureFromKeyframe} → 每帧 {@link decode}
 * → 页面离开时 {@link close}。配置失败时保留未配置状态，等下一个关键帧重试。
 *
 * 默认要求硬件解码；若浏览器拒绝该配置（机器没有硬解、驱动不支持当前
 * profile），只降级一次到 `no-preference`，不会每个关键帧都重试硬解。
 */
export class ScreenDecoder {
  /** 底层 WebCodecs 解码器；未配置时为 null。 */
  private decoder: VideoDecoder | null = null;
  /** 当前配置的 codec 字符串，供界面显示。 */
  private codec: string | null = null;
  /** 最近一帧的显示宽度（像素）；0 表示还没有观测到有效尺寸。 */
  private displayWidth = 0;
  /** 最近一帧的显示高度（像素）；0 表示还没有观测到有效尺寸。 */
  private displayHeight = 0;
  /** 下一帧使用的解码时间戳，单位微秒。 */
  private nextTimestampUs = 0;
  /** 是否仍优先请求硬件解码；首次失败后永久降级为 auto。 */
  private preferHardware = true;
  /** 当前解码路径，供界面显示。 */
  private acceleration: DecodeAcceleration = "hardware";
  /** 解码器代数：上一代解码器的迟到回调不能污染新一代状态。 */
  private generation = 0;
  /** 解码出帧后的回调；由构造参数注入。 */
  private readonly onFrame: DecodedFrameHandler;
  /** 解码错误回调；由构造参数注入。 */
  private readonly onError: DecoderErrorHandler;
  /** 解码器工厂；单测可注入假实现。 */
  private readonly createVideoDecoder: VideoDecoderFactory;
  /** 上游关键帧请求回调；由构造参数注入，默认空实现。 */
  private readonly onKeyframeRequest: KeyframeRequestHandler;

  // 刻意不用 TypeScript 的参数属性（constructor(private x: T)）：
  // 前端单测用 `node --experimental-strip-types` 直接跑 TS，该模式只做类型
  // 擦除、不做语法改写，参数属性会在加载阶段直接报错。
  constructor(
    onFrame: DecodedFrameHandler,
    onError: DecoderErrorHandler,
    createVideoDecoder: VideoDecoderFactory = defaultDecoderFactory,
    onKeyframeRequest: KeyframeRequestHandler = () => {},
  ) {
    this.onFrame = onFrame;
    this.onError = onError;
    this.createVideoDecoder = createVideoDecoder;
    this.onKeyframeRequest = onKeyframeRequest;
  }

  /** 当前 codec 字符串；尚未配置时为 null。 */
  get codecString(): string | null {
    return this.codec;
  }

  /** 当前解码路径；配置成功前保持 `hardware`（即将请求硬解）。 */
  get decodeAcceleration(): DecodeAcceleration {
    return this.acceleration;
  }

  /** 待解码队列长度，用于界面展示积压。 */
  get queueSize(): number {
    return this.decoder?.decodeQueueSize ?? 0;
  }

  /**
   * 用关键帧里的 SPS 配置解码器。
   *
   * 三种情况：
   * 1. 尚未配置：按 SPS 新建解码器；
   * 2. 已配置且 codec 没变：直接返回 true，不重建（避免每个 GOP 都抖动）；
   * 3. 已配置但 codec 变了：先 {@link reset} 丢掉旧实例，再按新参数重建。
   *
   * @param keyframeData 关键帧的 Annex-B 负载
   */
  configureFromKeyframe(keyframeData: Uint8Array): boolean {
    const codec = buildAvcCodecString(keyframeData);

    if (this.decoder && this.codec) {
      // 关键帧里没有 SPS（例如只带 IDR 切片）时保持现有配置继续用。
      if (!codec) return true;
      // profile/level 没变：复用现有解码器。
      if (codec === this.codec) return true;
      // 编码参数变了（典型场景：硬编切软编）。必须重置，否则 WebCodecs
      // 会继续按旧 profile 解码，表现为花屏或 NotSupportedError。
      this.reset("codec-change");
    }

    if (!codec) {
      this.onError("关键帧里没有找到 SPS，无法初始化解码器");
      // 没有 SPS 无法配置，通知上游补发一个带 SPS 的关键帧。
      this.onKeyframeRequest("recovery");
      return false;
    }

    // 每次尝试都新建解码器：WebCodecs 配置失败后实例不可复用。
    const attempt = (preferHardware: boolean) => {
      const generation = ++this.generation;
      const decoder = this.createVideoDecoder({
        output: (frame) => {
          if (generation !== this.generation) {
            // 这一代已被新解码器取代：迟到的帧直接释放，避免显存泄漏。
            frame.close();
            return;
          }
          // 分辨率变化检测：只有已经观测到有效尺寸后才比较，首帧不误判。
          // 0 在这里表示「尺寸未知」，不是画布尺寸。
          const width = frame.displayWidth;
          const height = frame.displayHeight;
          const hasSize = width > 0 && height > 0;
          const resolutionChanged =
            hasSize &&
            this.displayWidth > 0 &&
            this.displayHeight > 0 &&
            (width !== this.displayWidth || height !== this.displayHeight);
          if (hasSize) {
            this.displayWidth = width;
            this.displayHeight = height;
          }
          // 先交付这一帧（它就是新尺寸的首帧），再重置解码器，避免旧尺寸的
          // 参考帧继续影响后续解码。页面会在自己的 finally 里 close 该帧。
          this.onFrame(frame);
          if (resolutionChanged) {
            this.reset("resolution");
            this.onKeyframeRequest("resolution");
          }
        },
        error: (error) => this.handleDecoderError(error, generation),
      });
      decoder.configure({
        codec,
        colorSpace: SCREEN_COLOR_SPACE,
        optimizeForLatency: true,
        hardwareAcceleration: preferHardware ? ACCELERATION_PREFER_HARDWARE : ACCELERATION_NO_PREFERENCE,
      });
      return { decoder, generation };
    };

    let created: { decoder: VideoDecoder; generation: number };
    try {
      created = attempt(this.preferHardware);
    } catch (error) {
      if (!this.preferHardware) {
        this.onError(`无法初始化 H.264 解码器（${codec}）：${describeError(error)}`);
        // 配置不可用时只有新的关键帧才可能带来不同的 SPS，先请上游补发。
        this.onKeyframeRequest("recovery");
        return false;
      }
      // 显式硬解可能整体不被支持：只降级一次到 auto，之后不再反复试。
      this.preferHardware = false;
      this.acceleration = "auto";
      try {
        created = attempt(false);
      } catch (fallbackError) {
        this.onError(`无法初始化 H.264 解码器（${codec}）：${describeError(fallbackError)}`);
        this.onKeyframeRequest("recovery");
        return false;
      }
    }

    this.decoder = created.decoder;
    this.codec = codec;
    // 新配置下第一帧会重新登记尺寸，这里先清空旧的观测值。
    this.displayWidth = 0;
    this.displayHeight = 0;
    this.acceleration = this.preferHardware ? "hardware" : "auto";
    this.nextTimestampUs = 0;
    return true;
  }

  /**
   * 解码一个访问单元。
   *
   * @param data Annex-B 负载（已去掉 1 字节 Wire 标志）
   * @param keyframe 该帧是否为 IDR
   * @returns 是否真的提交给了解码器；未配置或提交失败时为 false。
   *          调用方据此立即释放渲染门控，避免等待永远不会到来的 output。
   */
  decode(data: Uint8Array, keyframe: boolean): boolean {
    const decoder = this.decoder;
    if (!decoder) return false;

    // 时间戳必须严格递增；用固定步长避免依赖墙钟。
    const timestamp = this.nextTimestampUs;
    this.nextTimestampUs += DECODE_TIMESTAMP_STEP_US;

    try {
      decoder.decode(
        new EncodedVideoChunk({
          type: keyframe ? "key" : "delta",
          timestamp,
          data,
        }),
      );
      return true;
    } catch (error) {
      this.onError(`提交解码帧失败：${describeError(error)}`);
      return false;
    }
  }

  /**
   * 把解码器重置到未配置状态，并让旧代的所有迟到回调失效。
   *
   * 调用后必须等下一个关键帧重新 {@link configureFromKeyframe}。本方法
   * 不主动请求关键帧：调用方最清楚触发原因（解码错误 / 分辨率变化 /
   * 渲染冻结），由它们自行调用 onKeyframeRequest，避免一次 reset 产生
   * 两条重复请求。
   *
   * @param reason 触发原因；只用于日志语义，状态清理与原因无关
   */
  reset(reason: KeyframeRequestReason): void {
    // 原因只承担可读性：状态清理对所有触发源完全一致。
    void reason;
    const decoder = this.decoder;
    this.decoder = null;
    this.codec = null;
    this.displayWidth = 0;
    this.displayHeight = 0;
    // 代数 +1：旧解码器排队中的帧回调一律按过期帧释放。
    this.generation += 1;
    this.nextTimestampUs = 0;
    if (!decoder) return;
    try {
      // reset 丢弃排队中的块；不同 WebView 版本对未配置实例的 reset
      // 行为略有差异，因此失败时继续走 close 兜底。
      decoder.reset();
    } catch {
      // 已处于 closed 状态时 reset 会抛异常，忽略后继续 close。
    }
    try {
      decoder.close();
    } catch {
      // 已经 closed 的解码器再 close 会抛异常，直接忽略。
    }
  }

  /** 关闭解码器并释放引用；可重复调用。 */
  close(): void {
    const decoder = this.decoder;
    this.decoder = null;
    this.codec = null;
    // 代数 +1：关闭后仍在排队的帧一律按过期帧释放。
    this.generation += 1;
    if (!decoder) return;
    try {
      decoder.close();
    } catch {
      // 已经 closed 的解码器再 close 会抛异常，直接忽略。
    }
  }

  /**
   * 解码器异步报错：清空引用，等下一个关键帧重建。
   *
   * 如果当时请求的是硬解，说明这条硬解路径不可用，下一次直接按 auto 配置。
   */
  private handleDecoderError(error: DOMException, generation: number): void {
    if (generation !== this.generation) return;
    this.decoder = null;
    this.codec = null;
    this.displayWidth = 0;
    this.displayHeight = 0;
    // 代数 +1：旧解码器可能还有排队帧，全部按过期帧丢弃。
    this.generation += 1;
    if (this.preferHardware) {
      this.preferHardware = false;
      this.acceleration = "auto";
    }
    this.onError(`H.264 解码失败：${error.message}`);
    // 参考链已断：通知上游立刻补一个关键帧，否则后续 delta 全是花屏。
    this.onKeyframeRequest("recovery");
  }
}
