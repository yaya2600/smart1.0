//! 面板「概览」页签：只读当前运行时会话的关键状态。
//!
//! 数据来自 aiChatStore 快照，不发新请求。
//! B13 边界：本面板不提供主题切换、插件、远程目标、日志级别与审计开关；
//! 这些不属于 AI 面板职责，避免把设置页能力搬进来。

import { useSyncExternalStore } from "react";
import { getAiChatSnapshot, subscribeAiChat } from "../../lib/aiChatStore";
import { resolveModel, resolveProvider, statusLabel } from "../../lib/aiRun";

/** 概览页。 */
export function AiOverviewPanel() {
  const snapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);

  const info = snapshot.aiInfo;
  const provider = resolveProvider(info, snapshot.provider);
  const model = resolveModel(provider, snapshot.model);

  // 工具调用总数覆盖所有轮次，便于一眼判断本会话的活动量。
  let toolCount = 0;
  for (const turn of snapshot.turns) toolCount += turn.state.tools.length;

  const latestTurn = snapshot.turns[snapshot.turns.length - 1] ?? null;

  return (
    <div className="flex-1 min-h-0 overflow-y-auto flex flex-col gap-3 p-2.5 text-xs text-text-2">
      <dl className="grid grid-cols-[88px_minmax(0,1fr)] gap-x-2.5 gap-y-1.5 m-0">
        <dt className="text-[11px] text-text-3">运行时</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">
          {info === null
            ? snapshot.statusLoading
              ? "读取中…"
              : "尚未读取"
            : info.available
              ? "可用"
              : "不可用"}
        </dd>

        <dt className="text-[11px] text-text-3">默认供应商</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{info?.default_provider ?? "未配置"}</dd>

        <dt className="text-[11px] text-text-3">当前供应商</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">
          {provider
            ? `${provider.label || provider.id}${provider.available ? "" : "（缺少密钥）"}`
            : "未选择"}
        </dd>

        <dt className="text-[11px] text-text-3">当前模型</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{model ?? "供应商默认"}</dd>

        <dt className="text-[11px] text-text-3">会话标题</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{snapshot.title || "新会话"}</dd>

        <dt className="text-[11px] text-text-3">轮次</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{snapshot.turns.length} 轮</dd>

        <dt className="text-[11px] text-text-3">工具调用</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{toolCount} 次</dd>

        <dt className="text-[11px] text-text-3">最近状态</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{latestTurn ? statusLabel(latestTurn.state.status) : "暂无对话"}</dd>

        <dt className="text-[11px] text-text-3">长期记忆</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{(info?.memory ?? info?.knowledge) ? "已绑定" : "未绑定"}</dd>

        <dt className="text-[11px] text-text-3">状态错误</dt>
        <dd className="m-0 text-[11px] text-text [overflow-wrap:anywhere]">{snapshot.statusError ?? "无"}</dd>
      </dl>

      <p className="px-2.5 py-2 border border-line rounded-sm bg-surface-2 text-text-3 text-xs leading-[1.6]">
        本面板只提供对话、概览与长期记忆。界面设置不承诺主题切换，也不提供插件、远程目标、日志级别或审计开关。
      </p>
    </div>
  );
}
