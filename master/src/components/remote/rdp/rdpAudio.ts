// RDP 声音回放：后端把 rdpsnd 的 PCM 块经 Tauri Channel 推来，每块前 8 字节是裸头
// （采样率 u32 / 声道数 u16 / 位深 u16，全部小端），后面才是 PCM。这里按块头里的
// 真实参数建 AudioBuffer，交 `AudioContext` 自行重采样；后端不再按 48k 立体声过滤。
//
// 为什么用 GainNode 而不是 suspend()：静音只该「听不见」，不该让时间轴停住。
// 保持调度时钟继续走，解禁时听到的永远是当前远端声音，不会把静音期间的旧声音补播出来。

/** 块头长度：采样率 4 + 声道数 2 + 位深 2，与后端 `encode_wave_block` 严格对应。 */
const WAVE_HEADER_LEN = 8;
/** 每个采样的字节数（只回放 16 bit PCM）。 */
const BYTES_PER_SAMPLE = 2;
/** 接受回放的位深；其它位深本播放器不解码。 */
const BITS_PER_SAMPLE = 16;
/** Int16 满量程：转 Float32 时除数。 */
const INT16_FULL_SCALE = 32_768;
/** 输出声道数：始终建双声道缓冲，单声道复制、多声道取前两路。 */
const OUTPUT_CHANNELS = 2;
/** 首块提前量（秒）：给 IPC 抖动留一点余量，避免第一块就 underrun。 */
const SCHEDULE_LEAD_SECONDS = 0.03;
/** 允许提前排队的上限（秒）：超过说明前端积压，直接回到当前时间，宁可丢一点也要压住延迟。 */
const MAX_QUEUE_SECONDS = 0.6;

/** 声音播放器句柄；AudioContext 不可用时调用方拿到 null 并静默跳过。 */
export interface RdpAudioPlayer {
  /** 送入一块「8 字节头 + PCM」数据。 */
  push(data: ArrayBuffer | Uint8Array): void;
  /** 在用户点击/按键手势里唤醒因 WebView 自动播放策略挂起的 AudioContext。 */
  unlock(): void;
  /** 切换静音：只改增益，不打断已排队的播放时钟。 */
  setMuted(muted: boolean): void;
  /** 关闭 AudioContext 并丢弃引用。 */
  dispose(): void;
}

/** 取可用的 AudioContext 构造器；旧 WebView 只有 webkit 前缀版本。 */
function resolveAudioContext(): typeof AudioContext | null {
  const standard = window.AudioContext;
  if (standard !== undefined) return standard;
  const legacy = (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  return legacy ?? null;
}

/** 允许回放的最小采样率（Hz）：低于此值 WebAudio `createBuffer` 会抛 `NotSupportedError`。 */
export const MIN_AUDIO_SAMPLE_RATE_HZ = 8_000;
/** 允许回放的最大采样率（Hz）：与后端 `audio.rs` 对齐，拦截畸形高频头。 */
export const MAX_AUDIO_SAMPLE_RATE_HZ = 192_000;
/** 允许回放的最小声道数。 */
export const MIN_AUDIO_CHANNELS = 1;
/** 允许回放的最大声道数：防止 65535 声道畸形头撑爆 `pendingSamples`。 */
export const MAX_AUDIO_CHANNELS = 8;

/** 块头解析结果。 */
export interface WaveHeader {
  /** 采样率（Hz），后端按服务端真实码流填写。 */
  rate: number;
  /** 声道数；1 单声道，2 立体声，>2 取前两路。 */
  channels: number;
  /** 位深（bit）。 */
  bits: number;
}

/**
 * 解析并校验 8 字节音频块头；长度不足、采样率越界或声道数非法时返回 `null`。
 *
 * 拆成导出纯函数便于单测直接覆盖畸形头，防止坏包冲进 `AudioContext.createBuffer` 抛异常
 * 卡死 Tauri Channel。
 */
export function parseWaveHeader(bytes: Uint8Array): WaveHeader | null {
  if (bytes.byteLength < WAVE_HEADER_LEN) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, WAVE_HEADER_LEN);
  const rate = view.getUint32(0, true);
  const channels = view.getUint16(4, true);
  const bits = view.getUint16(6, true);
  if (rate < MIN_AUDIO_SAMPLE_RATE_HZ || rate > MAX_AUDIO_SAMPLE_RATE_HZ) return null;
  if (channels < MIN_AUDIO_CHANNELS || channels > MAX_AUDIO_CHANNELS) return null;
  return { rate, channels, bits };
}

/**
 * 建立声音播放器。
 *
 * 返回 null 表示当前 WebView 不支持 Web Audio；调用方按「无声音」处理，
 * 不弹窗、不阻断画面。
 */
export function createRdpAudioPlayer(): RdpAudioPlayer | null {
  const AudioContextCtor = resolveAudioContext();
  if (AudioContextCtor === null) return null;

  let context: AudioContext;
  try {
    // 不指定 sampleRate：让 AudioContext 用设备原生率，块数据由它负责重采样，
    // 这样 44.1k / 单声道等降级格式也能正常出声。
    context = new AudioContextCtor({ latencyHint: "interactive" });
  } catch {
    return null;
  }

  const gain = context.createGain();
  gain.connect(context.destination);

  /** 下一块应该开始播放的上下文时间；0 表示还没排过。 */
  let nextPlayTime = 0;
  /** 当前码流采样率；变化时清空半个帧的缓存。 */
  let currentRate = 0;
  /** 当前码流声道数；变化时清空半个帧的缓存。 */
  let currentChannels = 0;
  /** 尚未凑成完整帧的采样（少于一个帧的声道数）。 */
  let pendingSamples: number[] = [];
  /** 上块剩下的单个字节（16 bit 采样被切断时）。 */
  let pendingByte: number | null = null;
  /** 不支持位深的警告只打一次，避免每块刷控制台。 */
  let warnedUnsupported = false;
  let muted = false;
  let disposed = false;

  /** 自动播放策略会让上下文停在 suspended；首块到达时尝试恢复，失败就等下一条。 */
  const ensureRunning = () => {
    if (context.state === "suspended") {
      void context.resume().catch(() => {
        // 没拿到用户手势时恢复会被拒；远端持续有声音会再试。
      });
    }
  };

  /** 把任意切分的字节拼成完整 16 bit 采样；奇数尾字节留给下一块。 */
  const mergeBytes = (bytes: Uint8Array): Uint8Array | null => {
    let merged: Uint8Array;
    if (pendingByte === null) {
      merged = bytes;
    } else {
      merged = new Uint8Array(bytes.length + 1);
      merged[0] = pendingByte;
      merged.set(bytes, 1);
    }
    if (merged.length < BYTES_PER_SAMPLE) {
      pendingByte = merged[0] ?? null;
      return null;
    }
    if (merged.length % BYTES_PER_SAMPLE === 1) {
      pendingByte = merged[merged.length - 1] ?? null;
      return merged.subarray(0, merged.length - 1);
    }
    pendingByte = null;
    return merged;
  };

  /** 采样入队：按真实声道数切帧，输出恒为双声道。 */
  const enqueue = (samples: Int16Array, header: WaveHeader) => {
    const { rate, channels } = header;
    const mergedLength = pendingSamples.length + samples.length;
    const merged = new Int16Array(mergedLength);
    merged.set(pendingSamples, 0);
    merged.set(samples, pendingSamples.length);
    pendingSamples = [];

    const frameCount = Math.floor(mergedLength / channels);
    const tailStart = frameCount * channels;
    for (let index = tailStart; index < mergedLength; index += 1) {
      pendingSamples.push(merged[index] ?? 0);
    }
    if (frameCount === 0) return;

    // W10：AudioContext 处于 suspended 时不要往队列里堆叠 AudioBufferSourceNode，
    // 否则用户首次点击唤醒瞬间会把积压音频一起爆音喷出；只尝试 resume 并丢弃当前块。
    if (context.state !== "running") {
      ensureRunning();
      return;
    }

    const now = context.currentTime;
    // W10：积压超过上限时丢弃新块而非把 nextPlayTime 倒回覆盖已排播区间（否则产生双声回音）。
    if (nextPlayTime > now + MAX_QUEUE_SECONDS) {
      return;
    }

    let buffer: AudioBuffer;
    try {
      buffer = context.createBuffer(OUTPUT_CHANNELS, frameCount, rate);
    } catch (error: unknown) {
      if (!warnedUnsupported) {
        warnedUnsupported = true;
        console.warn(`[rdp-audio] 创建音频缓冲失败（rate=${rate}）：`, error);
      }
      return;
    }
    const left = buffer.getChannelData(0);
    const right = buffer.getChannelData(1);
    for (let frame = 0; frame < frameCount; frame += 1) {
      const base = frame * channels;
      const leftSample = merged[base] ?? 0;
      // 单声道复制到左右两路；多声道只取前两路。
      const rightSample = channels > 1 ? merged[base + 1] ?? 0 : leftSample;
      left[frame] = leftSample / INT16_FULL_SCALE;
      right[frame] = rightSample / INT16_FULL_SCALE;
    }

    const source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(gain);
    source.onended = () => source.disconnect();

    // 首次或时钟欠载追赶到过去时，从当前时间留出小幅前导再排播。
    if (nextPlayTime < now) {
      nextPlayTime = now + SCHEDULE_LEAD_SECONDS;
    }
    source.start(nextPlayTime);
    nextPlayTime += buffer.duration;
  };

  /** 读块头；委托给可单测的纯函数 `parseWaveHeader`。 */
  const readHeader = (bytes: Uint8Array): WaveHeader | null => parseWaveHeader(bytes);

  return {
    push(data: ArrayBuffer | Uint8Array): void {
      if (disposed) return;
      const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
      const header = readHeader(bytes);
      if (header === null) return;
      if (header.bits !== BITS_PER_SAMPLE) {
        if (!warnedUnsupported) {
          warnedUnsupported = true;
          console.warn(`[rdp-audio] 不支持的位深 ${header.bits}，该码流将静音`);
        }
        return;
      }
      const pcm = bytes.subarray(WAVE_HEADER_LEN);
      if (pcm.byteLength === 0) return;

      // 采样率或声道数变化：旧块的半个帧不能再拼，直接丢弃缓存。
      if (header.rate !== currentRate || header.channels !== currentChannels) {
        if (currentRate !== 0) {
          pendingSamples = [];
          pendingByte = null;
        }
        currentRate = header.rate;
        currentChannels = header.channels;
      }

      ensureRunning();
      const merged = mergeBytes(pcm);
      if (merged === null) return;
      // Int16Array 要求字节偏移按 2 对齐；调用方若送来偏移视图就先拷一份。
      const aligned = merged.byteOffset % BYTES_PER_SAMPLE === 0 ? merged : merged.slice();
      // 现代 WebView 全部小端；Int16Array 直接读宿主字节序，与 RDP PCM 一致。
      const samples = new Int16Array(aligned.buffer, aligned.byteOffset, aligned.length >> 1);
      enqueue(samples, header);
    },
    unlock(): void {
      if (disposed) return;
      if (context.state === "suspended") {
        // 唤醒前清零旧排播时间点，避免恢复瞬间出现时间戳偏移或滞后。
        nextPlayTime = 0;
        ensureRunning();
      }
    },
    setMuted(next: boolean): void {
      if (disposed || muted === next) return;
      muted = next;
      gain.gain.value = muted ? 0 : 1;
      if (!muted) ensureRunning();
    },
    dispose(): void {
      if (disposed) return;
      disposed = true;
      pendingSamples = [];
      pendingByte = null;
      void context.close().catch(() => {
        // 已关闭或窗口销毁中：无需处理。
      });
    },
  };
}
