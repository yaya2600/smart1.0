//! 会话侧栏：列表、切换、重命名与删除。
//!
//! 删除与重命名需要原生确认框；执行中的会话禁止删除，避免任务丢失。

// 摘要类型只在这里用于列表渲染；增删改都通过仓库导出的动作函数执行，
// 组件自身不持有会话副本，因此不存在两份数据不同步的问题。
import type { AiConversationSummary } from "../../../lib/aiChatStore";
import {
  deleteAiConversation,
  renameAiConversation,
  switchAiConversation,
} from "../../../lib/aiChatStore";
import { conversationBadge, formatConversationTime } from "./format.ts";

/** 侧栏入参。 */
export interface ConversationSidebarProps {
  /** 所有会话摘要，按最近活动排序。 */
  conversations: AiConversationSummary[];
  /** 当前选中的会话 id。 */
  activeId: string;
}

/** 侧栏本体。 */
// 侧栏是纯受控组件：选中态与列表都由上层传入，点击只调用仓库动作。
export function ConversationSidebar(props: ConversationSidebarProps) {
  const { conversations, activeId } = props;

  // 删除前确认；执行中或启动中的会话直接拒绝，避免丢任务。
  // 删除是不可逆操作，三道保护：执行中直接返回、原生确认框二次确认、
  // 真正的删除由仓库完成并触发持久化。
  const handleDelete = (conversation: AiConversationSummary) => {
    // 运行中与发送中的会话都禁止删除：前者有后台 run 在跑，
    // 后者请求尚未返回，删掉会让事件回填找不到归属。
    if (conversation.running || conversation.sending) return;
    // 使用原生 confirm 而不是自绘弹窗：删除是低频破坏性操作，
    // 原生对话框能保证焦点锁定，不会被页面其他交互抢走。
    const confirmed = window.confirm(`删除会话「${conversation.title}」？聊天记录将无法恢复。`);
    // 取消时什么都不做，不留下「已删除但未确认」的中间态。
    if (confirmed) deleteAiConversation(conversation.id);
  };

  // 重命名只改标题；空标题与未修改直接忽略，由仓库兜底。
  // 重命名只改标题字段，不动会话内容与运行状态；
  // 空串与「没改动」直接忽略，避免产生无意义的持久化写入。
  const handleRename = (conversation: AiConversationSummary) => {
    // 预填当前标题，用户可以直接微调；返回 null 表示点了取消。
    const next = window.prompt("会话名称", conversation.title);
    if (next === null) return;
    // 先裁剪再比较，防止只加了空格就被当成有效修改。
    const trimmed = next.trim();
    if (trimmed.length === 0 || trimmed === conversation.title) return;
    renameAiConversation(conversation.id, trimmed);
  };

  // 结构：头部计数 → 可滚动列表 → 底部说明，列表超出高度时只滚动中段。
  return (
    <aside className="ai-chat-sidebar" aria-label="会话列表">
      {/* 头部固定不滚动，数字直接取列表长度，不额外维护计数状态 */}
      <div className="ai-chat-sidebar-head">
        {/* 标题与计数并列，计数是当前会话总数而不是在线数 */}
        <span>会话</span>
        {/* 数字随列表长度变化，不需要单独的刷新按钮 */}
        <span className="ai-chat-sidebar-count">{conversations.length}</span>
      </div>
      <div className="ai-chat-conversation-list">
        {/* 每个会话在渲染时现算徽标与选中态，避免在数据层冗余存派生值 */}
        {conversations.map((conversation) => {
          // 徽标文案由运行状态推导（执行中 / 待确认 / 发送中），
          // 没有需要提示的状态时返回 null。
          const badge = conversationBadge(conversation);
          // 选中判定只比较 id，标题重复也不会串高亮。
          const active = conversation.id === activeId;
          return (
            <div
              className={active ? "ai-chat-conversation is-active" : "ai-chat-conversation"}
              key={conversation.id}
            >
              <button
                type="button"
                className="ai-chat-conversation-main"
                onClick={() => switchAiConversation(conversation.id)}
                title={conversation.title}
              >
                {/* 标题过长由 CSS 省略，原生 title 属性提供完整内容 */}
                <span className="ai-chat-conversation-title">{conversation.title}</span>
                <span className="ai-chat-conversation-meta">
                  {/* 时间取最近活动时刻，相对格式由 format 模块统一 */}
                  <span>{formatConversationTime(conversation.updatedAtMs)}</span>
                  {badge ? <span className={`ai-chat-status ${badge.tone}`}>{badge.label}</span> : null}
                </span>
              </button>
              <button
                type="button"
                className="ai-chat-conversation-rename"
                onClick={() => handleRename(conversation)}
                title="重命名会话"
                aria-label={`重命名会话 ${conversation.title}`}
              >
                {/* 铅笔符号直接作为按钮内容，不引入图标字体 */}
                ✎
              </button>
              <button
                type="button"
                className="ai-chat-conversation-delete"
                onClick={() => handleDelete(conversation)}
                disabled={conversation.running || conversation.sending}
                title={
                  conversation.running || conversation.sending
                    ? "执行中的会话不能删除"
                    : "删除会话"
                }
                aria-label={`删除会话 ${conversation.title}`}
              >
                {/* 叉号按钮在执行中禁用，禁用原因写在 title 里 */}
                ×
              </button>
            </div>
          );
        })}
      </div>
      {/* 底部一句话说明模型作用域，减少用户对全局切换的误解 */}
      <div className="ai-chat-sidebar-foot">模型选择只影响当前会话</div>
    </aside>
  );
}
