//! Agent 双栏文件管理入口：组装 Agent FS 适配器并交给统一双栏视图渲染。
//!
//! 布局、排序筛选、多选、右键菜单、拖抽屉与底部状态条都在
//! `unified/UnifiedFileBrowser.tsx`；本文件只保留对外的组件契约与适配器挂载。

import { UnifiedFileBrowser } from "./unified/UnifiedFileBrowser.tsx";
import { useAgentFsAdapter } from "./unified/AgentFsAdapter.tsx";

/** 主视图入参。 */
export interface FileBrowserProps {
  /** 目标 agent id（由工作台一级标签固定）。 */
  agentId: string;
  /** 工作台内是否当前可见；隐藏时不上报选中文件到 AI 上下文（W17）。 */
  active?: boolean;
}

/** Agent 双栏文件管理主视图。 */
export function FileBrowser({ agentId, active = true }: FileBrowserProps) {
  const adapter = useAgentFsAdapter({ agentId });
  return <UnifiedFileBrowser adapter={adapter} active={active} />;
}
