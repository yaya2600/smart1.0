//! 仓库生命周期：首次挂载时读一次 AI 状态，并建立事件桥。
//!
//! 这两件事都必须与组件生命周期解耦：页面切走再切回来不能重复订阅，
//! 也不能因为组件卸载而丢掉进行中的 run。

import { getAiStatus } from "../runApi.ts";
import { startAiEventBridge } from "./bridge.ts";
import { describeError } from "./model.ts";
import { revalidateRestoredTurns } from "./revalidate.ts";
import { commit, getStarted, markStarted, setAiInfo, setStatusError, setStatusLoading } from "./state.ts";

/** 状态刷新防重入标记；并发调用只保留第一次。 */
let statusGuard = false;

/** 读取 AI 可用性与供应商目录；失败时保留旧值，只记录错误。 */
// 用模块级布尔量做防重入：页面重复挂载或多个组件同时初始化时，
// 只让第一个请求落地，避免状态被后到的旧响应覆盖。
export async function refreshAiStatus(): Promise<void> {
  if (statusGuard) return;
  statusGuard = true;
  setStatusLoading(true);
  commit();
  try {
    setAiInfo(await getAiStatus());
    setStatusError(null);
    // 手动刷新同时核对一次历史轮次：本地缓存的「执行中」可能早已失效，
    // 这一步让用户不必重启进程也能把卡住的发送按钮解出来。
    void revalidateRestoredTurns();
  } catch (caught) {
    setStatusError(describeError(caught));
  } finally {
    statusGuard = false;
    setStatusLoading(false);
    commit();
  }
}

/**
 * 首次挂载时初始化：建立事件桥、读一次模型状态、核对历史轮次。
 *
 * 事件桥先起：状态读取失败只影响下拉框，不能挡住 run 的增量推送。
 * 核对必须每次都跑：本地持久化的 `running` 与后端真实状态可能早已分叉，
 * 不核对就会把发送按钮永久锁死。
 */
// 只初始化一次：标记置位后再调用直接返回，事件桥不会重复订阅。
// 三个副作用都不 await，避免阻塞首屏；各自的错误在内部消化。
export function ensureAiChatStarted(): void {
  if (getStarted()) return;
  markStarted();
  void startAiEventBridge();
  // 先核对历史轮次：后端可能早已把孤儿 run 收敛掉，本地仍是「执行中」。
  void revalidateRestoredTurns();
  void refreshAiStatus();
}
