//! 面板「蒸馏」页签：把当前会话送进知识库蒸馏弹窗。
//!
//! 复用既有 AiDistillDialog 与 aiChatStore 快照，不新建请求通道。
//! 不可用时给出唯一原因，避免用户点击后才发现条件不满足。

import { useMemo, useState, useSyncExternalStore } from "react";
import { AiDistillDialog } from "../../../components/AiDistillDialog";
import { Button } from "../../../components/ui/button";
import { getAiChatSnapshot, subscribeAiChat } from "../../../lib/aiChatStore";
import { isLiveStatus, resolveModel, resolveProvider } from "../../../lib/aiRun";

/** 蒸馏页。 */
export function DistillTab() {
  const snapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);
  const [open, setOpen] = useState(false);

  const provider = resolveProvider(snapshot.aiInfo, snapshot.provider);
  const model = resolveModel(provider, snapshot.model);

  const activeTurn = useMemo(
    () => snapshot.turns.find((turn) => turn.runId !== null && isLiveStatus(turn.state.status)) ?? null,
    [snapshot.turns],
  );

  // 只解释第一个不满足的条件；全部满足时返回 null。
  const blockedReason =
    snapshot.aiInfo === null
      ? "正在读取 AI 状态…"
      : !snapshot.aiInfo.knowledge
        ? "未绑定知识库，暂不能蒸馏"
        : activeTurn !== null
          ? "当前指令执行中，结束后再蒸馏"
          : snapshot.turns.length === 0
            ? "当前会话还没有消息"
            : null;

  return (
    <div className="ai-tab-pane">
      <dl className="ai-kv">
        <dt>会话 ID</dt>
        <dd>{snapshot.sessionId || "尚未创建"}</dd>
        <dt>供应商</dt>
        <dd>{provider?.label || provider?.id || "未选择"}</dd>
        <dt>模型</dt>
        <dd>{model ?? "供应商默认"}</dd>
        <dt>轮次</dt>
        <dd>{snapshot.turns.length} 轮</dd>
      </dl>

      {blockedReason ? (
        <p className="ai-note">{blockedReason}</p>
      ) : (
        <Button variant="primary" size="sm" type="button" onClick={() => setOpen(true)}>
          蒸馏本会话
        </Button>
      )}

      <p className="ai-note">
        蒸馏会把当前会话交给模型抽取候选知识，保存动作必须由你手动勾选确认；不会自动写库。
      </p>

      {open ? (
        <AiDistillDialog
          sessionId={snapshot.sessionId}
          provider={provider?.id ?? null}
          model={model}
          onClose={() => setOpen(false)}
        />
      ) : null}
    </div>
  );
}
