//! 屏幕帧渲染门控：保证「上一帧还没上屏」时不再向解码器堆新帧。
//!
//! 为什么需要它：WebCodecs 的 `decode()` 是异步的，调用后立刻返回，真正出帧
//! 在 `output` 回调里。如果拉帧循环每 33ms 投递一帧而解码器内部还在排队，
//! `decodeQueueSize` 会持续增长，表现为延迟越来越大、内存/显存持续上涨。
//! 本模块在「提交解码」这一层做背压：一帧提交后到它上屏前，普通帧一律丢弃，
//! 只有关键帧（IDR）可以穿透。
//!
//! 为什么丢帧后必须等关键帧：H.264 的 P/B 帧依赖前面的参考帧。中途丢掉任意
//! 一帧后，后续 delta 帧的参考链已经断了，继续解码只会得到花屏。因此门控在
//! 第一次丢帧时就把状态切到 `frozen`，并通知调用方向上游请求关键帧；在关键帧
//! 到达之前所有 delta 帧都保持丢弃。
//!
//! 为什么需要 ticket：关键帧可以「穿透」在途帧，此时新关键帧会取代旧的在途帧。
//! 如果旧帧的 `output` 回调迟到，没有票据就无法分辨它属于哪一次提交，会把新帧
//! 的 pending 状态误清掉。每次放行都发一张单调递增的票据，只有当前票据的
//! `frameRendered` / `frameDropped` 才生效，迟到的旧票据直接忽略。
//!
//! 本文件是纯逻辑，不依赖 DOM / WebCodecs / React，便于用 node --test 覆盖。

/** 门控状态。 */
export type ScreenRenderGateState =
  | "idle" // 空闲：没有在途帧，也没有断链，可以接受任意帧
  | "pending" // 等待：已提交一帧，等它真正上屏
  | "frozen"; // 冻结：参考链已断，只接受关键帧

/** 单帧的准入决策。 */
export interface ScreenFrameDecision {
  /** 是否允许把这一帧提交给解码器。 */
  readonly admit: boolean;
  /**
   * 是否应立刻向上游请求关键帧。
   *
   * 只在「刚进入冻结」的那一次为 true：避免解码卡顿时每来一帧就发一次请求，
   * 把控制面刷爆。后续的 delta 帧仍然丢弃，但不再重复请求。
   */
  readonly requestKeyframe: boolean;
  /**
   * 放行帧的票据编号，从 1 开始单调递增；未放行时为 0。
   *
   * 提交解码成功后把该票据保存下来，等 `output` 回调里回传；只有票据与当前
   * 在途帧一致时 {@link frameRendered} / {@link frameDropped} 才会生效。
   */
  readonly ticket: number;
}

/** 门控统计快照，全部是累计值（`pendingMs` 除外）。 */
export interface ScreenRenderGateStats {
  /** 已放行并提交给解码器的帧数。 */
  admittedFrames: number;
  /** 因参考链断裂或上一帧未上屏而被丢弃的 delta 帧数。 */
  droppedFrames: number;
  /** 进入冻结状态的次数（一次连续冻结只计一次）。 */
  frozenEpisodes: number;
  /** 冻结期间靠关键帧恢复的次数。 */
  keyframeRecoveries: number;
  /** 历史最长「提交到上屏」耗时，单位毫秒。 */
  maxPendingMs: number;
  /** 当前这一帧已经等待的时长，单位毫秒；没有在途帧时为 0。 */
  pendingMs: number;
}

/** 时钟函数：默认用 `performance.now()`，单测可注入假时钟。 */
export type ScreenRenderClock = () => number;

/** 默认时钟；单位毫秒，单调递增（performance.now 的语义）。 */
const defaultClock: ScreenRenderClock = () => performance.now();

/** 默认允许并发在途的解码帧数上限（单帧兼容旧单测；60 fps 生产链路传入 4 喂饱硬解流水线）。 */
const DEFAULT_MAX_IN_FLIGHT: number = 1;

/**
 * 屏幕帧渲染门控。
 *
 * 使用约定：
 * 1. 提交解码前调用 {@link beginFrame}；
 * 2. 解码出的帧交给页面并 `drawImage` 后调用 {@link frameRendered(ticket)}；
 * 3. 页面没能消费这一帧（画布不存在 / 绘制异常）时调用
 *    {@link frameDropped(ticket)}，两种回调都会释放对应在途槽位，
 *    避免永久卡死。
 *
 * 流水线深度（`maxInFlight`）：
 * WebCodecs 硬件解码器天然是异步流水线，60 fps（16.7 ms/帧）下允许 2~4 帧并发在途
 * 才能不触发误冻结；一旦积压达到 `maxInFlight` 仍立刻丢 delta 并切 `frozen`，
 * 既喂饱硬解吞吐，又把延迟死锁在几十毫秒以内。
 */
export class ScreenRenderGate {
  /** 当前状态，对外只读。 */
  private currentState: ScreenRenderGateState = "idle";
  /** 当前仍在途的帧票据 → 提交时刻（毫秒）。 */
  private readonly inFlightTickets = new Map<number, number>();
  /** 允许并发在途的最大帧数（>= 1）。 */
  private readonly maxInFlight: number;
  /** 参考链是否已断（丢过帧或解码器报错），此时只接受关键帧。 */
  private needsKeyframe = false;
  /** 下一张票据编号；跨 reset 保持单调，避免旧票据与新票据撞号。 */
  private nextTicket = 1;
  /** 累计放行帧数。 */
  private admittedFrames = 0;
  /** 累计丢弃 delta 帧数。 */
  private droppedFrames = 0;
  /** 累计冻结次数。 */
  private frozenEpisodes = 0;
  /** 累计关键帧恢复次数。 */
  private keyframeRecoveries = 0;
  /** 历史最长在途时长，单位毫秒。 */
  private maxPendingMs = 0;
  /** 注入的时钟。 */
  private readonly now: ScreenRenderClock;

  constructor(now: ScreenRenderClock = defaultClock, maxInFlight: number = DEFAULT_MAX_IN_FLIGHT) {
    this.now = now;
    this.maxInFlight = Math.max(1, Math.floor(maxInFlight));
  }

  /** 当前门控状态。 */
  get state(): ScreenRenderGateState {
    return this.currentState;
  }

  /** 当前在途帧数量。 */
  get inFlightCount(): number {
    return this.inFlightTickets.size;
  }

  /** 取一份统计快照；每次返回新对象，调用方可以安全持有。 */
  get stats(): ScreenRenderGateStats {
    return {
      admittedFrames: this.admittedFrames,
      droppedFrames: this.droppedFrames,
      frozenEpisodes: this.frozenEpisodes,
      keyframeRecoveries: this.keyframeRecoveries,
      maxPendingMs: this.maxPendingMs,
      pendingMs: this.currentPendingMs(),
    };
  }

  /**
   * 判定一帧是否放行。
   *
   * @param keyframe 该帧是否为 IDR 关键帧
   * @returns 放行与否；被丢弃且首次进入冻结时 `requestKeyframe` 为 true
   */
  beginFrame(keyframe: boolean): ScreenFrameDecision {
    // 情况一：参考链已断。delta 全部丢弃，关键帧用于恢复。
    if (this.needsKeyframe) {
      if (!keyframe) {
        this.droppedFrames += 1;
        this.currentState = "frozen";
        return { admit: false, requestKeyframe: false, ticket: 0 };
      }
      this.keyframeRecoveries += 1;
      this.needsKeyframe = false;
      // 关键帧恢复会重置解码器，旧代在途票据全部失效。
      this.inFlightTickets.clear();
      const ticket = this.markPending();
      return { admit: true, requestKeyframe: false, ticket };
    }

    // 情况二：流水线未满，直接放行（关键帧在有旧在途帧时先穿透清旧槽，与旧单测口径一致）。
    if (this.inFlightTickets.size < this.maxInFlight) {
      if (keyframe && this.inFlightTickets.size > 0 && this.maxInFlight === 1) {
        this.keyframeRecoveries += 1;
        this.inFlightTickets.clear();
      }
      const ticket = this.markPending();
      return { admit: true, requestKeyframe: false, ticket };
    }

    // 情况三：在途队列已满（解码器真积压）。
    if (!keyframe) {
      // 普通帧丢弃，并标记参考链已断；只有首次进入冻结时请求关键帧。
      this.droppedFrames += 1;
      this.needsKeyframe = true;
      this.currentState = "frozen";
      this.frozenEpisodes += 1;
      return { admit: false, requestKeyframe: true, ticket: 0 };
    }

    // 关键帧穿透：清空旧在途票据，由调用方重置解码器后从新 IDR 起步。
    this.keyframeRecoveries += 1;
    this.inFlightTickets.clear();
    const ticket = this.markPending();
    return { admit: true, requestKeyframe: false, ticket };
  }

  /**
   * 一帧已经由页面绘制上屏（或已被 `frame.close()` 释放）。
   *
   * @param ticket {@link beginFrame} 返回的票据；过期票据会被忽略
   */
  frameRendered(ticket: number): void {
    this.completeOutstandingFrame(ticket);
  }

  /**
   * 一帧没能上屏（画布缺失、绘制异常）；按完成处理，避免门控永久挂起。
   *
   * @param ticket {@link beginFrame} 返回的票据；过期票据会被忽略
   */
  frameDropped(ticket: number): void {
    this.completeOutstandingFrame(ticket);
  }

  /**
   * 标记参考链失效（解码器报错、分辨率变化等）。
   *
   * 调用后所有 delta 帧都会被丢弃，直到下一个关键帧。已经处于冻结状态时
   * 不重复计数，避免统计被刷高。
   */
  invalidate(): void {
    this.inFlightTickets.clear();
    if (this.needsKeyframe) {
      this.currentState = "frozen";
      return;
    }
    this.needsKeyframe = true;
    this.currentState = "frozen";
    this.frozenEpisodes += 1;
  }

  /**
   * 连接重建时清空状态与统计。
   *
   * 注意：票据计数器 `nextTicket` 故意不清零。旧连接迟到的回调可能带着
   * 很小的票据号，如果 reset 后重新从 1 发号，就会与旧票据撞号，让旧回调
   * 误清掉新连接的 pending 状态。
   */
  reset(): void {
    this.currentState = "idle";
    this.inFlightTickets.clear();
    this.needsKeyframe = false;
    this.admittedFrames = 0;
    this.droppedFrames = 0;
    this.frozenEpisodes = 0;
    this.keyframeRecoveries = 0;
    this.maxPendingMs = 0;
  }

  /** 把新票据记入在途表并记录提交时刻。 */
  private markPending(): number {
    const ticket = this.nextTicket;
    this.nextTicket += 1;
    this.inFlightTickets.set(ticket, this.now());
    this.currentState = "pending";
    this.admittedFrames += 1;
    return ticket;
  }

  /**
   * 在途帧结束：更新最长等待时间，并决定回到 idle / pending / frozen。
   *
   * 只有仍存在于在途表里的票据才会生效；迟到旧帧的票据直接忽略。
   */
  private completeOutstandingFrame(ticket: number): void {
    if (ticket === 0) return;
    const submittedAt = this.inFlightTickets.get(ticket);
    if (submittedAt === undefined) return;
    this.inFlightTickets.delete(ticket);
    const elapsed = Math.max(0, this.now() - submittedAt);
    if (elapsed > this.maxPendingMs) {
      this.maxPendingMs = elapsed;
    }
    // 只要丢过帧就必须等关键帧，不能直接回到 idle 继续吃 delta。
    if (this.needsKeyframe) {
      this.currentState = "frozen";
    } else {
      this.currentState = this.inFlightTickets.size > 0 ? "pending" : "idle";
    }
  }

  /** 最老在途帧已等待的时长；没有在途帧时固定为 0。 */
  private currentPendingMs(): number {
    if (this.inFlightTickets.size === 0) return 0;
    let oldest = Number.POSITIVE_INFINITY;
    for (const submittedAt of this.inFlightTickets.values()) {
      if (submittedAt < oldest) oldest = submittedAt;
    }
    return Math.max(0, this.now() - oldest);
  }
}
