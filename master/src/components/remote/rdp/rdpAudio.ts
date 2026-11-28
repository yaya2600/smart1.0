// RDP 声音回放：后端把 rdpsnd 的 PCM 块经 Tauri Channel 原样推来，
// 这里转成 Web Audio 缓冲排队播放。后端不碰声卡，静音也在前端做。
//
// 为什么用 GainNode 而不是 suspend()：静音只该「听不见」，不该让时间轴停住。
// 保持调度时钟继续走，解禁时听到的永远是当前远端声音，不会把静音期间的旧声音补播出来。

/** 远端音频格式：48 kHz / 16 bit / 立体声，与后端 `AudioBackend` 通告一致。 */
const SAMPLE_RATE = 48_000;
/** 声道数：左右交错存放。 */
const CHANNEL_COUNT = 2;
/** 每个采样的字节数（16 bit）。 */
const BYTES_PER_SAMPLE = 2;
/** Int16 满量程：转 Float32 时除数。 */
const INT16_FULL_SCALE = 32_768;
/** 首块提前量（秒）：给 IPC 抖动留一点余量，避免第一块就 underrun。 */
const SCHEDULE_LEAD_SECONDS = 0.03;
/** 允许提前排队的上限（秒）：超过说明前端积压，直接回到当前时间，宁可丢一点也要压住延迟。 */
const MAX_QUEUE_SECONDS = 0.6;

/** 声音播放器句柄；AudioContext 不可用时调用方拿到 null 并静默跳过。 */
export interface RdpAudioPlayer {
  /** 送入一块 PCM（任意切分，内部会处理奇数字节与半个立体声帧）。 */
  push(data: ArrayBuffer | Uint8Array): void;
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

/**
 * 建立声音播放器。
 *
 * 返回 null 表示当前 WebView 不支持 Web Audio，或 48 kHz 上下文创建失败；
 * 调用方按「无声音」处理，不弹窗、不阻断画面。
 */
export function createRdpAudioPlayer(): RdpAudioPlayer | null {
  const AudioContextCtor = resolveAudioContext();
  if (AudioContextCtor === null) return null;

  let context: AudioContext;
  try {
    context = new AudioContextCtor({ sampleRate: SAMPLE_RATE, latencyHint: "interactive" });
  } catch {
    return null;
  }

  const gain = context.createGain();
  gain.connect(context.destination);

  /** 下一块应该开始播放的上下文时间；0 表示还没排过。 */
  let nextPlayTime = 0;
  /** 尚未凑成完整立体声帧的半个采样。 */
  let pendingSample: number | null = null;
  /** 上块剩下的单个字节（16 bit 采样被切断时）。 */
  let pendingByte: number | null = null;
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

  /** 采样入队：不足一帧就留着，凑够再建 AudioBuffer。 */
  const enqueue = (samples: Int16Array) => {
    const leading = pendingSample === null ? 0 : 1;
    const frameCount = Math.floor((samples.length + leading) / CHANNEL_COUNT);
    if (frameCount === 0) {
      if (samples.length > 0) pendingSample = samples[0] ?? null;
      return;
    }

    const buffer = context.createBuffer(CHANNEL_COUNT, frameCount, SAMPLE_RATE);
    const left = buffer.getChannelData(0);
    const right = buffer.getChannelData(1);
    let sampleIndex = 0;
    let frame = 0;

    if (pendingSample !== null && samples.length > 0) {
      left[0] = pendingSample / INT16_FULL_SCALE;
      right[0] = (samples[0] ?? 0) / INT16_FULL_SCALE;
      pendingSample = null;
      sampleIndex = 1;
      frame = 1;
    }

    for (; sampleIndex + 1 < samples.length; sampleIndex += CHANNEL_COUNT) {
      left[frame] = (samples[sampleIndex] ?? 0) / INT16_FULL_SCALE;
      right[frame] = (samples[sampleIndex + 1] ?? 0) / INT16_FULL_SCALE;
      frame += 1;
    }
    if (sampleIndex < samples.length) pendingSample = samples[sampleIndex] ?? null;

    const source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(gain);
    source.onended = () => source.disconnect();

    const now = context.currentTime;
    // 首次、时钟漂到过去、或积压太深：都从当前时间重新起算。
    if (nextPlayTime < now || nextPlayTime > now + MAX_QUEUE_SECONDS) {
      nextPlayTime = now + SCHEDULE_LEAD_SECONDS;
    }
    source.start(nextPlayTime);
    nextPlayTime += buffer.duration;
  };

  return {
    push(data: ArrayBuffer | Uint8Array): void {
      if (disposed) return;
      const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
      if (bytes.byteLength === 0) return;
      ensureRunning();
      const merged = mergeBytes(bytes);
      if (merged === null) return;
      // Int16Array 要求字节偏移按 2 对齐；调用方若送来偏移视图就先拷一份。
      const aligned = merged.byteOffset % BYTES_PER_SAMPLE === 0 ? merged : merged.slice();
      // 现代 WebView 全部小端；Int16Array 直接读宿主字节序，与 RDP PCM 一致。
      const samples = new Int16Array(aligned.buffer, aligned.byteOffset, aligned.length >> 1);
      enqueue(samples);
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
      pendingSample = null;
      pendingByte = null;
      void context.close().catch(() => {
        // 已关闭或窗口销毁中：无需处理。
      });
    },
  };
}