//! 会话侧栏：列表、切换、重命名与删除。
//!
//! 重命名与删除都用 shadcn Dialog（Radix）承载：焦点陷阱、Esc 关闭、
//! 遮罩点击关闭与滚动锁都由 Radix 负责，组件这里只维护「当前在编辑哪一条」。
//! 执行中（running / sending）的会话禁止删除，避免后台 run 的事件回填找不到归属。

import { useState } from "react";
import { IconClose, IconSearch, IconTrash } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Input } from "../../../components/ui/input";
import type { AiConversationSummary } from "../../../lib/aiChatStore";
import { cn } from "../../../lib/utils";
import { deleteAiConversation, renameAiConversation, switchAiConversation } from "../../../lib/aiChatStore";
import { CONVERSATION_BADGE_CLASS, conversationBadge, formatConversationTime } from "./format.ts";
import { filterConversations, groupConversations } from "./sidebarGroups.ts";

/** 侧栏入参。 */
export interface ConversationSidebarProps {
  /** 所有会话摘要，按最近活动排序。 */
  conversations: AiConversationSummary[];
  /** 当前选中的会话 id。 */
  activeId: string;
  /** 追加类名：常驻侧栏用它做断点隐藏，抽屉用它改成绝对定位与更宽尺寸。 */
  className?: string;
  /** 切换会话后的回调：抽屉用它自动收起，常驻侧栏不传。 */
  onAfterSwitch?: () => void;
  /** 传入后头部右侧显示关闭按钮：抽屉用它收起，常驻侧栏不传。 */
  onClose?: () => void;
}

/** 侧栏本体。 */
// 侧栏是纯受控组件：选中态与列表都由上层传入，点击只调用仓库动作。
// 唯一的本地状态是「正在重命名 / 正在删除哪一条」，属于弹窗开关，不进仓库。
export function ConversationSidebar(props: ConversationSidebarProps) {
  const { conversations, activeId } = props;

  // 正在重命名的会话；null 表示弹窗关闭。同时作为弹窗的受控 open 依据。
  const [renaming, setRenaming] = useState<AiConversationSummary | null>(null);
  // 重命名输入框的草稿值；打开弹窗时预填当前标题，关闭时清空。
  const [renameDraft, setRenameDraft] = useState("");
  // 正在等待删除确认的会话；null 表示删除弹窗关闭。
  const [deleting, setDeleting] = useState<AiConversationSummary | null>(null);
  // 搜索词只影响列表显示，不进仓库；清空即恢复完整列表。
  const [search, setSearch] = useState("");

  // 先按标题过滤再分组：分组只切段不重排，组内顺序沿用仓库的最近活动倒序。
  const visible = filterConversations(conversations, search);
  const groups = groupConversations(visible, Date.now());

  // 打开重命名弹窗：把当前标题放进草稿，用户可以整段替换或微调。
  const openRename = (conversation: AiConversationSummary) => {
    setRenameDraft(conversation.title);
    setRenaming(conversation);
  };

  // 提交重命名：空串与「没改动」都直接关闭，不产生无意义的持久化写入。
  // 真正的写入由仓库完成，成功后列表会随快照刷新。
  const submitRename = () => {
    if (!renaming) return;
    const trimmed = renameDraft.trim();
    if (trimmed.length > 0 && trimmed !== renaming.title) {
      renameAiConversation(renaming.id, trimmed);
    }
    setRenaming(null);
    setRenameDraft("");
  };

  // 删除确认：执行中与发送中的会话直接拒绝，连弹窗都不打开，
  // 这样用户不会看到「可以确认但点了没用」的死路。
  const openDelete = (conversation: AiConversationSummary) => {
    if (conversation.running || conversation.sending) return;
    setDeleting(conversation);
  };

  // 确认删除：仓库负责持久化与快照广播，这里只关弹窗。
  const confirmDelete = () => {
    if (!deleting) return;
    deleteAiConversation(deleting.id);
    setDeleting(null);
  };

  return (
    // 侧栏固定宽度、独立滚动：主区再长也不会把它挤出视口。
    <aside
      className={cn("flex w-[220px] shrink-0 flex-col border-r border-line bg-surface-2", props.className)}
      aria-label="会话列表"
    >
      {/* 头部固定不滚动；计数直接取列表长度，不额外维护派生状态。 */}
      <div className="border-b border-line px-3 py-2">
        <div className="flex items-center justify-between">
          <span className="text-[11px] font-semibold tracking-wide text-text-2">会话</span>
          <span className="flex items-center gap-1">
            <span className="rounded-full bg-surface-3 px-1.5 py-0.5 font-mono text-[10px] text-text-3">
              {conversations.length}
            </span>
            {/* 抽屉形态才有关闭按钮；常驻侧栏没有「关掉」的概念。 */}
            {props.onClose ? (
              <Button
                type="button"
                size="icon-sm"
                variant="ghost"
                onClick={props.onClose}
                aria-label="关闭会话列表"
              >
                <IconClose className="i-12" />
              </Button>
            ) : null}
          </span>
        </div>

        {/* 搜索只过滤标题；输入框做小一号，避免侧栏头部占掉太多列表高度。 */}
        <div className="relative mt-2">
          <IconSearch className="pointer-events-none absolute left-2 top-1/2 i-12 -translate-y-1/2 text-text-3" />
          <Input
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            placeholder="搜索会话"
            aria-label="搜索会话"
            className="h-7 pl-7 text-[11.5px]"
          />
        </div>
      </div>

      {/* 列表区是唯一可滚动段；space-y 让相邻行有呼吸，不靠 margin 叠。 */}
      <div className="min-h-0 flex-1 space-y-1 overflow-y-auto p-1.5">
        {visible.length === 0 ? (
          <div className="px-2 py-6 text-center text-[11px] text-text-3">没有匹配的会话</div>
        ) : null}
        {groups.map((group) => (
          <div key={group.label}>
            <div className="px-1.5 pb-1 pt-1.5 text-[10px] font-semibold tracking-wide text-text-3">
              {group.label}
            </div>
            <div className="space-y-0.5">
              {group.items.map((conversation) => {
                // 徽标文案与色调由运行状态推导；没有需要提示的状态时返回 null。
                const badge = conversationBadge(conversation);
                // 选中判定只比较 id，标题重复也不会串高亮。
                const active = conversation.id === activeId;
                // 执行中或发送中的会话不允许删除，行内按钮同步禁用并给出原因。
                const deleteDisabled = conversation.running || conversation.sending;
                return (
                  <div
                    key={conversation.id}
                    // group 用于让行内操作按钮在悬停 / 键盘聚焦时显形，平时不抢视觉。
                    className={`group flex items-stretch rounded-sm border transition-colors ${
                      active
                        ? "border-line-strong bg-surface shadow-[var(--shadow-1)]"
                        : "border-transparent hover:bg-surface/70"
                    }`}
                  >
                    {/* 主体按钮：点击切换会话，标题过长时省略，完整内容交给原生 title。 */}
                    <button
                      type="button"
                      className="min-w-0 flex-1 px-2 py-1.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      onClick={() => {
                        switchAiConversation(conversation.id);
                        // 抽屉形态下点完就收起；常驻侧栏没有回调，行为不变。
                        props.onAfterSwitch?.();
                      }}
                      title={conversation.title}
                    >
                      <span
                        className={`block truncate text-[12px] ${
                          active ? "font-semibold text-text" : "font-medium text-text-2"
                        }`}
                      >
                        {conversation.title}
                      </span>
                      <span className="mt-0.5 flex items-center gap-1.5 text-[10.5px] text-text-3">
                        {/* 时间取最近活动时刻，相对格式由 format 模块统一 */}
                        <span className="shrink-0">{formatConversationTime(conversation.updatedAtMs)}</span>
                        {badge ? (
                          <span
                            className={`truncate rounded-full px-1.5 py-px text-[9.5px] font-semibold ${CONVERSATION_BADGE_CLASS[badge.tone]}`}
                          >
                            {badge.label}
                          </span>
                        ) : null}
                      </span>
                    </button>

                    {/* 行内操作：默认透明，悬停整行或键盘聚焦时显形，避免列表噪声。
                  两者都是 icon-sm 幽灵按钮，尺寸与行高对齐。 */}
                    <div className="flex items-center gap-0.5 pr-1 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100">
                      <Button
                        type="button"
                        size="icon-sm"
                        variant="ghost"
                        onClick={() => openRename(conversation)}
                        title="重命名会话"
                        aria-label={`重命名会话 ${conversation.title}`}
                      >
                        {/* 铅笔图标用手写 SVG，避免为一个图标引入额外依赖 */}
                        <svg
                          className="size-3.5"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth={1.7}
                          strokeLinecap="round"
                          strokeLinejoin="round"
                          aria-hidden="true"
                        >
                          <path d="M4 20h4l10-10-4-4L4 16v4z" />
                          <path d="M13.5 6.5l4 4" />
                        </svg>
                      </Button>
                      <Button
                        type="button"
                        size="icon-sm"
                        variant="ghost"
                        onClick={() => openDelete(conversation)}
                        disabled={deleteDisabled}
                        title={deleteDisabled ? "执行中的会话不能删除" : "删除会话"}
                        aria-label={`删除会话 ${conversation.title}`}
                      >
                        <IconClose className="i-12" />
                      </Button>
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        ))}
      </div>

      {/* 底部一句话说明模型作用域，减少用户对「全局切换」的误解。 */}
      <div className="border-t border-line px-3 py-2 text-[10.5px] text-text-3">模型选择只影响当前会话</div>

      {/* ── 重命名弹窗 ─────────────────────────────────────────────── */}
      {/* 受控 open：Esc / 遮罩关闭时统一走 onOpenChange，顺手清空草稿。 */}
      <Dialog
        open={renaming !== null}
        onOpenChange={(open) => {
          if (!open) {
            setRenaming(null);
            setRenameDraft("");
          }
        }}
      >
        <DialogContent className="max-w-sm">
          {/* 用 form 包住内容，回车即可提交，不必再手写 keydown 监听。 */}
          <form
            className="grid gap-4"
            onSubmit={(event) => {
              event.preventDefault();
              submitRename();
            }}
          >
            <DialogHeader>
              <DialogTitle>重命名会话</DialogTitle>
              <DialogDescription>只改标题，不影响会话内容与执行状态。</DialogDescription>
            </DialogHeader>
            {/* autoFocus 让键盘用户打开即可输入；Radix 会先聚焦容器再交给它。 */}
            <Input
              value={renameDraft}
              onChange={(event) => setRenameDraft(event.target.value)}
              placeholder="输入新的会话名称"
              aria-label="会话名称"
              autoFocus
            />
            <DialogFooter>
              <Button type="button" variant="soft" onClick={() => setRenaming(null)}>
                取消
              </Button>
              {/* 空标题没有意义，直接禁用保存，避免出现无名会话。 */}
              <Button type="submit" variant="primary" disabled={renameDraft.trim().length === 0}>
                保存
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>

      {/* ── 删除确认弹窗 ─────────────────────────────────────────────── */}
      {/* 破坏性操作：标题写明会话名，描述强调不可恢复，主按钮用 danger。 */}
      <Dialog open={deleting !== null} onOpenChange={(open) => (!open ? setDeleting(null) : null)}>
        <DialogContent className="max-w-sm">
          <DialogHeader>
            <DialogTitle>删除会话</DialogTitle>
            <DialogDescription>
              删除「{deleting?.title ?? ""}」后，这条会话的聊天记录将无法恢复。
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button type="button" variant="soft" onClick={() => setDeleting(null)}>
              取消
            </Button>
            <Button type="button" variant="danger" onClick={confirmDelete}>
              <IconTrash className="i-12" />
              删除
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </aside>
  );
}
