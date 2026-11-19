//! 文件传输页入口：只做参数透传，布局与数据在 `pages/files/` 下。
//!
//! 保留这个薄壳是为了让路由与 `App.tsx` 的 import 路径不变；
//! 页面拆成双栏、动作条、历史三个独立模块后，各自都能单独测试与复用。

import { FileBrowser } from "./files/FileBrowser.tsx";

/**
 * 文件传输页。
 *
 * @param initialAgentId 从会话抽屉带入的目标 agent；为空时自动选第一个会话
 */
export function Files({ initialAgentId }: { initialAgentId?: string }) {
  return <FileBrowser initialAgentId={initialAgentId} />;
}
