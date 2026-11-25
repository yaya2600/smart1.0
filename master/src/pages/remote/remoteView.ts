// 远程页「现场记忆」：页签、选中目标与待打开会话。
// 会话总览的 SSH / RDP 页签点「连接」后要跳到 /remote 并直接落在终端，
// 所以把读写逻辑抽成独立模块，两个页面共用同一份键名与解析规则。
// 用 sessionStorage（随窗口关闭清空），不用 localStorage，避免跨次启动记住一个已被删除的 id。
import type { RemoteProtocol } from "../../lib/remoteApi";

/** 存储键名；只在本模块使用，页面不再各自硬编码字符串。 */
const REMOTE_VIEW_KEY = "smartlink.remote.view";

/** 一次现场快照：所在协议页签、选中目标 id、待打开会话 id。 */
export interface RemoteViewSnapshot {
  /** 协议页签 */
  tab: RemoteProtocol;
  /** 选中的远程目标 id；null 表示没有选中 */
  selectedId: number | null;
  /** 待打开的会话 id；从会话总览连接后跳转时带上，null 表示不指定 */
  sessionId: number | null;
}

/** 从 sessionStorage 还原现场；存储不可用或内容损坏时返回 null，按默认值打开。 */
export function readRemoteView(): RemoteViewSnapshot | null {
  try {
    const raw = sessionStorage.getItem(REMOTE_VIEW_KEY);
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as { tab?: unknown; selectedId?: unknown; sessionId?: unknown };
    const tab: RemoteProtocol = parsed.tab === "rdp" ? "rdp" : "ssh";
    const selectedId = typeof parsed.selectedId === "number" ? parsed.selectedId : null;
    const sessionId = typeof parsed.sessionId === "number" ? parsed.sessionId : null;
    return { tab, selectedId, sessionId };
  } catch {
    // 隐私模式禁用存储、或旧格式解析失败：退回默认值即可，不阻断页面
    return null;
  }
}

/** 写入现场；存储不可用（隐私模式 / 配额满）时静默失败，页面功能不受影响。 */
export function writeRemoteView(snapshot: RemoteViewSnapshot): void {
  try {
    sessionStorage.setItem(REMOTE_VIEW_KEY, JSON.stringify(snapshot));
  } catch {
    // 记忆失败不影响连接与列表，不向用户抛错
  }
}
