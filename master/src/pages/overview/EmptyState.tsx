// 首页空态：加载中 / 连接失败 / 无会话 / 筛选无结果四种情况共用一套排版。
import type { ReactElement } from "react";
import { EmptyState } from "../../components/ui/empty-state";

/** 空态内容：图标、标题、说明、可选操作、面板脚摘要与错误配色。 */
export interface EmptyStateView {
  /** 空态图标 */
  icon: ReactElement;
  /** 主标题 */
  title: string;
  /** 说明文案 */
  detail: string;
  /** 可选操作按钮组；空态至少给一个可点动作，避免只有说明没有出口 */
  actions: ReactElement[];
  /** 面板脚左侧摘要 */
  foot: string;
  /** 是否使用错误语义配色 */
  isError: boolean;
}

/** 空态区块入参。 */
export interface EmptyStateBlockProps {
  /** 当前空态内容 */
  state: EmptyStateView;
  /** 原始错误文本，用于 p 标签的 title 提示 */
  error: string | null;
}

/** 渲染空态；与表格互斥显示，父组件用 is-empty 类切换。 */
export function EmptyStateBlock({ state, error }: EmptyStateBlockProps) {
  return (
    <EmptyState
      table
      isError={state.isError}
      icon={state.icon}
      title={state.title}
      description={<span title={error ?? undefined}>{state.detail}</span>}
      actions={state.actions.length > 0 ? <>{state.actions}</> : undefined}
    />
  );
}


