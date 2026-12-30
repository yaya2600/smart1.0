//! 对话页顶栏：当前会话标题，以及刷新与新建两个入口。
//!
//! 供应商与模型选择已下移到输入框底部（Codex 式 pill），顶栏只保留会话级动作；
//! 窄屏（< lg）时左侧额外给出会话抽屉的开关按钮，宽屏不显示。

import { IconMenu, IconTerminal } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { PanelHeader, PanelTitle, PanelTitleGroup } from "../../../components/ui/panel-header";

/** 顶栏入参：只收展示所需的值与点击回调。 */
// 顶栏不读模块状态，选择器搬走后这里只剩纯展示字段，
// 因此可以在任何页面复用，也便于用静态 props 做快照测试。
export interface ChatHeaderBarProps {
  /** 当前会话标题。 */
  title: string;
  /** 状态读取是否在途，用于禁用刷新按钮。 */
  statusLoading: boolean;
  /** 窄屏抽屉当前是否打开；仅用于 aria-expanded。 */
  sidebarOpen: boolean;
  /** 切换窄屏会话抽屉。 */
  onToggleSidebar: () => void;
  /** 刷新 AI 状态。 */
  onRefresh: () => void;
  /** 新建会话。 */
  onNewConversation: () => void;
}

/** 顶栏本体。 */
export function ChatHeaderBar(props: ChatHeaderBarProps) {
  const { title } = props;

  return (
    <PanelHeader className="gap-2">
      {/* 标题组可能很长：标题本身单行省略，完整内容放进 title 提示。 */}
      <PanelTitleGroup className="min-w-0">
        {/* 抽屉开关只在窄屏出现；宽屏侧栏常驻，不需要入口。 */}
        <Button
          variant="ghost"
          size="icon-sm"
          type="button"
          className="lg:hidden"
          onClick={props.onToggleSidebar}
          aria-label={props.sidebarOpen ? "关闭会话列表" : "打开会话列表"}
          aria-expanded={props.sidebarOpen}
        >
          <IconMenu className="i-14" />
        </Button>
        <PanelTitle className="shrink-0">
          <IconTerminal className="i-14" /> AI 对话
        </PanelTitle>
        <span className="max-w-[220px] truncate text-[12px] font-semibold text-text-2" title={title}>
          {title}
        </span>
      </PanelTitleGroup>

      {/* 刷新与新建在执行中也保持可用：它们不改变当前 run 的状态机。 */}
      <div className="flex items-center gap-2.5">
        <Button
          variant="soft"
          size="sm"
          type="button"
          onClick={props.onRefresh}
          disabled={props.statusLoading}
        >
          {props.statusLoading ? "读取中…" : "同步"}
        </Button>
        <Button variant="primary" size="sm" type="button" onClick={props.onNewConversation}>
          新会话
        </Button>
      </div>
    </PanelHeader>
  );
}
