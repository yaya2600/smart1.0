// SFTP 双栏文件管理入口：组装 SFTP 适配器并交给统一双栏视图渲染。
// 布局、排序筛选、多选、右键菜单与底部状态条都在
// `pages/files/unified/UnifiedFileBrowser.tsx`；本文件只保留对外的组件契约与适配器挂载。

import { UnifiedFileBrowser } from "../../files/unified/UnifiedFileBrowser.tsx";
import { useSftpAdapter } from "./SftpAdapter.tsx";
import type { SftpController } from "./useSftp";

/** SFTP 双栏视图入参。 */
export interface SftpBrowserProps {
  /** 后端 SSH/SFTP 会话 id。 */
  sessionId: number;
  /** 当前标签是否可见；隐藏时不上报选中文件到 AI 上下文。 */
  active?: boolean;
  /** `useSftp` 返回的目录与编辑控制器。 */
  controller: SftpController;
}

/** SFTP 双栏文件管理主视图。 */
export function SftpBrowser({ sessionId, active = true, controller }: SftpBrowserProps) {
  const adapter = useSftpAdapter({ sessionId, controller });
  return <UnifiedFileBrowser adapter={adapter} active={active} />;
}
