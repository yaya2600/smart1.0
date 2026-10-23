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
 * 单个屏幕流的 H.264 解码器。
 *
 * 生命周期：首个关键帧调用 {@link configureFromKeyframe} → 每帧 {@link decode}
 * → 页面离开时 {@link close}。配置失败时保留未配置状态，等下一个关键帧重试。
 */
export class ScreenDecoder {
  /** 底层 WebCodecs 解码器；未配置时为 null。 */
  private decoder: VideoDecoder | null = null;
  /** 当前配置的 codec 字符串，供界面显示。 */
  private codec: string | null = null;
  /** 下一帧使用的解码时间戳，单位微秒。 */
  private nextTimestampUs = 0;
  /** 解码出帧后的回调；由构造参数注入。 */
  private readonly onFrame: DecodedFrameHandler;
  /** 解码错误回调；由构造参数注入。 */
  private readonly onError: DecoderErrorHandler;

  // 刻意不用 TypeScript 的参数属性（constructor(private x: T)）：
  // 前端单测用 `node --experimental-strip-types` 直接跑 TS，该模式只做类型
  // 擦除、不做语法改写，参数属性会在加载阶段直接报错。
  constructor(onFrame: DecodedFrameHandler, onError: DecoderErrorHandler) {
    this.onFrame = onFrame;
    this.onError = onError;
  }

  /** 当前 codec 字符串；尚未配置时为 null。 */
  get codecString(): string | null {
    return this.codec;
  }

  /** 待解码队列长度，用于界面展示积压。 */
  get queueSize(): number {
    return this.decoder?.decodeQueueSize ?? 0;
  }

  /**
   * 用关键帧里的 SPS 配置解码器；已配置时直接返回 true。
   *
   * @param keyframeData 关键帧的 Annex-B 负载
   */
  configureFromKeyframe(keyframeData: Uint8Array): boolean {
    if (this.decoder) return true;

    const codec = buildAvcCodecString(keyframeData);
    if (!codec) {
      this.onError("关键帧里没有找到 SPS，无法初始化解码器");
      return false;
    }

    let decoder: VideoDecoder;
    try {
      decoder = new VideoDecoder({
        output: (frame) => this.onFrame(frame),
        error: (error) => {
          // 解码器进入 closed 状态后不能复用；清空引用，等下一个关键帧重建。
          this.decoder = null;
          this.codec = null;
          this.onError(`H.264 解码失败：${error.message}`);
        },
      });
      decoder.configure({ codec, optimizeForLatency: true });
    } catch (error) {
      this.onError(
        `无法初始化 H.264 解码器（${codec}）：${error instanceof Error ? error.message : String(error)}`,
      );
      return false;
    }

    this.decoder = decoder;
    this.codec = codec;
    this.nextTimestampUs = 0;
    return true;
  }

  /**
   * 解码一个访问单元。
   *
   * @param data Annex-B 负载（已去掉 1 字节 Wire 标志）
   * @param keyframe 该帧是否为 IDR
   */
  decode(data: Uint8Array, keyframe: boolean): void {
    const decoder = this.decoder;
    if (!decoder) return;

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
    } catch (error) {
      this.onError(
        `提交解码帧失败：${error instanceof Error ? error.message : String(error)}`,
      );
    }
  }

  /** 关闭解码器并释放引用；可重复调用。 */
  close(): void {
    const decoder = this.decoder;
    this.decoder = null;
    this.codec = null;
    if (!decoder) return;
    try {
      decoder.close();
    } catch {
      // 已经 closed 的解码器再 close 会抛异常，直接忽略。
    }
  }
}