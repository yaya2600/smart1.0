// RDP 声音静音开关：标题栏按钮与画面组件共用同一份状态，并落盘到 localStorage。
//
// 为什么不用 React Context：开关在标题栏、消费者在远程页深处，层级上跨了路由；
// 一份进程内小存储 + useSyncExternalStore 比一层层透传 props 稳定，也不会重新挂载就丢状态。

/** 本地持久化键；沿用前端 localStorage 的 smartlink 前缀。 */
const STORAGE_KEY = "smartlink.rdp.audioMuted";

/** 读取上次选择；读不到或存储被禁用时默认不静音。 */
function loadMuted(): boolean {
  try {
    return window.localStorage.getItem(STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

let muted = loadMuted();
const listeners = new Set<() => void>();

/** 当前是否静音；useSyncExternalStore 的快照函数。 */
export function isAudioMuted(): boolean {
  return muted;
}

/** 变更通知：先广播再落盘，界面切换不等存储。 */
function notify(): void {
  for (const listener of listeners) listener();
}

/** 设置静音状态；值没变时什么都不做。 */
export function setAudioMuted(next: boolean): void {
  if (muted === next) return;
  muted = next;
  try {
    window.localStorage.setItem(STORAGE_KEY, next ? "1" : "0");
  } catch {
    // 存储不可用（隐私模式等）：本次会话内仍然生效。
  }
  notify();
}

/** 切换静音；标题栏按钮直接调用。 */
export function toggleAudioMuted(): void {
  setAudioMuted(!muted);
}

/** 订阅变更；返回退订函数，形状符合 useSyncExternalStore 的 subscribe。 */
export function subscribeAudioMuted(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}