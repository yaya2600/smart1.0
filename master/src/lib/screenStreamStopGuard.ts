//! 屏幕流停止去抖：防止 React StrictMode 的「挂载 → 清理 → 再挂载」
//! 把刚启动的推流立刻停掉。
//!
//! 背景：开发模式下 React 会故意执行一次 effect 清理再重新挂载。若清理时
//! 立刻下发 2590 stop，agent 会先收到两次 start（两次挂载各一次），
//! 再收到一次 stop，表现为画面刚出来就断流。
import { stopScreenStream } from "./screenStreamCommand.ts";

/**
 * 离开屏幕页后延迟停止推流的时间，单位毫秒。
 *
 * 取值要足够覆盖 StrictMode 的清理 → 再挂载间隔（通常小于 100 ms），
 * 同时短到用户真正离开页面后不会长时间空烧 GPU。
 */
export const SCREEN_STREAM_STOP_GRACE_MS = 500;

/** 真正发送停止命令的函数；抽出来便于单测替换。 */
export type ScreenStreamStopSender = (agentId: string) => Promise<unknown>;

/** 延迟停止器：按 agent 维护各自的定时器。 */
export interface ScreenStreamStopGuard {
  /** 安排一次延迟停止；同一 agent 重复调用会重新计时。 */
  schedule(agentId: string): void;
  /** 取消尚未触发的停止。 */
  cancel(agentId: string): void;
  /** 是否还有未触发的停止（仅测试与诊断使用）。 */
  hasPending(agentId: string): boolean;
}

/**
 * 创建延迟停止器。
 *
 * @param sendStop 发送 2590 stop 的函数
 * @param graceMs 延迟时长，单位毫秒
 */
export function createScreenStreamStopGuard(
  sendStop: ScreenStreamStopSender,
  graceMs = SCREEN_STREAM_STOP_GRACE_MS,
): ScreenStreamStopGuard {
  // 以 agent id 为键：切换会话时，旧会话的停止仍会按时执行
  const timers = new Map<string, ReturnType<typeof setTimeout>>();

  const cancel = (agentId: string): void => {
    const timer = timers.get(agentId);
    if (timer === undefined) return;
    clearTimeout(timer);
    timers.delete(agentId);
  };

  return {
    schedule(agentId) {
      // 同一 agent 反复离开（StrictMode）只保留最后一次计时
      cancel(agentId);
      const timer = setTimeout(() => {
        timers.delete(agentId);
        // 停止失败不提示：页面通常已经卸载，留待下次进入时重新启动
        void sendStop(agentId).catch(() => undefined);
      }, graceMs);
      timers.set(agentId, timer);
    },
    cancel,
    hasPending(agentId) {
      return timers.has(agentId);
    },
  };
}

/** 页面共用的单例：跨 StrictMode 的两轮 effect 保持同一份定时器表。 */
export const screenStreamStopGuard = createScreenStreamStopGuard(stopScreenStream);
