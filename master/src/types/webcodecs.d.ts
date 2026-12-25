// WebCodecs（H.264 解码）最小类型声明。
//
// 为什么需要这个文件：master 的 TypeScript 是 5.6，内置的 lib.dom.d.ts 里
// 还没有 WebCodecs 的 `VideoDecoder` / `EncodedVideoChunk` / `VideoFrame`。
// 直接引用会让 `tsc` 报 `Cannot find name 'VideoDecoder'`。
//
// 这里只声明本仓库真正用到的那部分 API，签名与 W3C WebCodecs 规范一致；
// 不引入 `@types/dom-webcodecs` 是为了少一个依赖，且避免与未来 TS 内置声明
// 冲突时出现重复成员。
//
// 注意：本文件没有 import/export，属于全局声明脚本，声明直接进入全局作用域。

/** 解码出一帧时回调；`VideoFrame` 用完必须调用 `close()` 释放显存。 */
type VideoDecoderOutputCallback = (frame: VideoFrame) => void;

/** 解码器进入不可恢复的错误状态时回调；之后必须重新构造解码器。 */
type VideoDecoderErrorCallback = (error: DOMException) => void;

/** 构造解码器的两个回调。 */
interface VideoDecoderInit {
  /** 每解出一帧调用一次。 */
  output: VideoDecoderOutputCallback;
  /** 解码出错调用一次，随后解码器进入 closed 状态。 */
  error: VideoDecoderErrorCallback;
}

/** 解码器配置里的色彩空间提示（W3C WebCodecs VideoColorSpaceInit）。 */
interface VideoColorSpaceInit {
  /** 色度原色：BT.709 / BT.470BG / SMPTE 170M。 */
  primaries?: "bt709" | "bt470bg" | "smpte170m";
  /** 传输函数：BT.709 / SMPTE 170M / sRGB。 */
  transfer?: "bt709" | "smpte170m" | "iec61966-2-1";
  /** 矩阵系数：RGB / BT.709 / BT.470BG / SMPTE 170M。 */
  matrix?: "rgb" | "bt709" | "bt470bg" | "smpte170m";
  /** 是否全范围；false 表示有限范围（16–235）。 */
  fullRange?: boolean;
}

/** 解码器配置。Annex-B 码流的 SPS/PPS 在码流内，因此不给 description。 */
interface VideoDecoderConfig {
  /** 形如 `avc1.640028`；必须与码流 SPS 的 profile/level 匹配。 */
  codec: string;
  /** 提示底层优先低延迟而非吞吐。 */
  optimizeForLatency?: boolean;
  /**
   * 码流色彩空间提示。
   *
   * 部分硬件编码器不在 SPS VUI 里写色彩描述，解码器会默认按 BT.601
   * 解释导致偏色；显式声明与发送端一致的 BT.709 有限范围可避免误判。
   */
  colorSpace?: VideoColorSpaceInit;
  /**
   * 硬件加速偏好（W3C WebCodecs）。
   *
   * - `prefer-hardware`：要求使用硬件解码器；
   * - `no-preference`：由浏览器自选（有硬解通常仍会走硬解）；
   * - `prefer-software`：强制软件解码。
   *
   * 只是提示，不保证一定满足；配置不受支持时 configure() 会抛异常。
   */
  hardwareAcceleration?: "no-preference" | "prefer-hardware" | "prefer-software";
}

/** 待解码数据块的类型：关键帧（IDR）或普通帧。 */
type EncodedVideoChunkType = "key" | "delta";

/** 构造待解码数据块的参数。 */
interface EncodedVideoChunkInit {
  /** 关键帧还是普通帧。 */
  type: EncodedVideoChunkType;
  /** 微秒时间戳，必须单调不减。 */
  timestamp: number;
  /** Annex-B 负载。 */
  data: BufferSource;
}

/** 一段待解码的 H.264 数据。 */
declare class EncodedVideoChunk {
  constructor(init: EncodedVideoChunkInit);
  /** 该块的类型。 */
  readonly type: EncodedVideoChunkType;
  /** 该块的时间戳（微秒）。 */
  readonly timestamp: number;
}

/** 解码后的一帧图像。 */
declare class VideoFrame {
  /** 显示宽度（像素）。 */
  readonly displayWidth: number;
  /** 显示高度（像素）。 */
  readonly displayHeight: number;
  /** 释放这一帧占用的资源；不调用会持续占用显存。 */
  close(): void;
}

/** 浏览器提供的 H.264/H.265 等格式的硬件/软件解码器。 */
declare class VideoDecoder {
  constructor(init: VideoDecoderInit);
  /** 当前排队等待解码的块数量。 */
  readonly decodeQueueSize: number;
  /** 当前状态：unconfigured / configured / closed。 */
  readonly state: "unconfigured" | "configured" | "closed";
  /** 配置解码参数；同一实例可重复 configure。 */
  configure(config: VideoDecoderConfig): void;
  /** 提交一个待解码块；未 configure 时调用会抛异常。 */
  decode(chunk: EncodedVideoChunk): void;
  /**
   * 把解码器重置到未配置状态。
   *
   * 排队中的待解码块会被丢弃，之后必须重新 configure 才能继续使用。
   * 用于关键帧穿透、分辨率变化或丢包后修复参考链。
   */
  reset(): void;
  /** 关闭解码器，释放底层资源。 */
  close(): void;
}
