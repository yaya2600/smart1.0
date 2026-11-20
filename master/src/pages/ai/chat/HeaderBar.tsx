//! 对话页顶栏：当前会话标题，以及刷新、蒸馏、新建三个入口。
//!
//! 供应商与模型选择已下移到输入框底部（Codex 式 pill），顶栏只保留会话级动作；
//! 窄屏（< lg）时左侧额外给出会话抽屉的开关按钮，宽屏不显示。

import { IconMenu, IconTerminal } from "../../../components/icons";
import { Button } from "../../../components/ui/button";

/** 顶栏入参：只收展示所需的值与点击回调。 */
// 顶栏不读模块状态，选择器搬走后这里只剩纯展示字段，
// 因此可以在任何页面复用，也便于用静态 props 做快照测试。
export interface ChatHeaderBarProps {
  /** 当前会话标题。 */
  title: string;
  /** 状态读取是否在途，用于禁用刷新按钮。 */
  statusLoading: boolean;
  /** 是否绑定知识库，决定「蒸馏本会话」是否可用。 */
  hasKnowledge: boolean;
  /** 当前会话是否已有消息。 */
  hasTurns: boolean;
  /** 是否有 run 正在执行；执行中不允许蒸馏。 */
  running: boolean;
  /** 窄屏抽屉当前是否打开；仅用于 aria-expanded。 */
  sidebarOpen: boolean;
  /** 切换窄屏会话抽屉。 */
  onToggleSidebar: () => void;
  /** 刷新 AI 状态。 */
  onRefresh: () => void;
  /** 打开蒸馏弹窗。 */
  onDistill: () => void;
  /** 新建会话。 */
  onNewConversation: () => void;
}

/** 顶栏本体。 */
export function ChatHeaderBar(props: ChatHeaderBarProps) {
  const { title } = props;

  // 蒸馏需要同时满足：知识库已绑定、当前没有 run 在执行、会话里已有内容。
  // 三者缺一都会让蒸馏请求没有意义，所以统一在这里判定。
  const distillDisabled = !props.hasKnowledge || props.running || !props.hasTurns;
  // 悬停提示只解释第一个不满足的原因，可用时保持 undefined。
  const distillTitle = !props.hasKnowledge
    ? "未绑定知识库"
    : props.running
      ? "当前指令执行中，结束后再蒸馏"
      : undefined;

  return (
    // .panel-head 负责左右分栏与底部分隔线；这里只补动作区间距。
    <div className="panel-head">
      {/* 标题组可能很长：标题本身单行省略，完整内容放进 title 提示。 */}
      <div className="panel-title-group min-w-0">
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
        <span className="panel-title shrink-0">
          <IconTerminal className="i-14" /> AI 对话
        </span>
        <span className="max-w-[220px] truncate text-[11.5px] font-semibold text-text-2" title={title}>
          {title}
        </span>
      </div>

      {/* 刷新与新建在执行中也保持可用：它们不改变当前 run 的状态机。
          只有蒸馏受执行状态限制，因为摘要必须读到完整的轮次内容。
          三个动作统一 sm 尺寸，避免顶栏按钮比正文更抢眼。 */}
      <div className="flex items-center gap-2.5">
        <Button
          variant="soft"
          size="sm"
          type="button"
          onClick={props.onRefresh}
          disabled={props.statusLoading}
        >
          {props.statusLoading ? "读取中…" : "刷新状态"}
        </Button>
        <Button
          variant="soft"
          size="sm"
          type="button"
          onClick={props.onDistill}
          disabled={distillDisabled}
          title={distillTitle}
        >
          蒸馏本会话
        </Button>
        <Button variant="primary" size="sm" type="button" onClick={props.onNewConversation}>
          新会话
        </Button>
      </div>
    </div>
  );
}
