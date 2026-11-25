//! 会话动作：发送、停止与恢复。
//!
//! 统一顺序：先在本地插入占位轮次并提交界面，再调用 Tauri command，
//! 最后用命令返回的快照校正本地状态。命令失败只把错误写进当前轮次，
//! 不影响其它会话，也不丢已经拿到的历史。
//! run 的后续推进由 `ai:token` / `agent:event` 事件桥负责，这里不再轮询。
//!
//! 并发保护分三层：
//! - sendingIds / stoppingIds / resumingIds 防止同一会话重复发命令；
//! - activeTurnOf 保证一个会话最多只有一个在途 run；
//! - 所有异步回调在落地前重新按 id 查找轮次，避免中途被删除后写回幽灵数据。

import type { AttachedContextItem } from "../../../components/AiPanel/ContextChips.tsx";
import { AI_CHAT_QUEUE_LIMIT } from "../chatState/constants.ts";
import { titleFromInstruction } from "../chatState/index.ts";
import type { AiConversation, ChatTurn } from "../chatState/types.ts";
import { applySnapshot } from "../runEvents.ts";
import { normalizeServerSessionId, resolveModel, resolveProvider } from "../runNormalize.ts";
import { cancelAiRun, resumeAiRun, startAiRun } from "../runApi.ts";
import { describeError, emptyState, isDefaultTitle, newLocalId } from "./model.ts";
import { updateConversation, updateTurn } from "./mutate.ts";
import { enqueuePrompt, takeNextQueued } from "./queue.ts";
import {
  activeConversation,
  activeTurnOf,
  commit,
  findConversation,
  getAiInfo,
  resumingIds,
  sendingIds,
  stoppingIds,
} from "./state.ts";

/**
 * 采用服务端返回的会话 ID；服务端可能新生成或规范化 ID。
 *
 * 只在新 ID 合法且与当前值不同时写入，避免每条命令都触发一次持久化。
 */
// 会话 id 以服务端为准：本地只做规范化与去重写入，不自行生成。
export function adoptServerSessionId(conversationId: string, serverSessionId: unknown): void {
  const next = normalizeServerSessionId(serverSessionId);
  if (next === null) return;
  const current = findConversation(conversationId);
  if (current === null || current.sessionId === next) return;
  updateConversation(conversationId, (conversation) => ({ ...conversation, sessionId: next }));
}

/**
 * 启动一轮 run 的共用实现：先插占位、再发命令、最后按快照收敛。
 *
 * 发送与「重新生成」只有两点不同：指令来源，以及是否清空草稿。
 * 把共用逻辑收在这里，避免两套占位/失败处理漂移。
 *
 * @returns 是否真的发出（护栏拦截时返回 false）
 */
async function startTurn(
  conversation: AiConversation,
  instruction: string,
  attachedContext: AttachedContextItem[] | undefined,
  clearDraft: boolean,
): Promise<"started" | "queued" | "blocked"> {
  // 同一会话同时只允许一条在途指令；启动请求在途时连入队都不做，
  // 避免同一次点击被记录两次。
  if (sendingIds.has(conversation.id)) return "blocked";
  // 已有 run 在跑：新指令入队，等终态事件自动续发，不打断当前任务。
  if (activeTurnOf(conversation) !== null) {
    if (!enqueuePrompt(conversation.id, instruction)) return "blocked";
    // 普通发送入队后清空草稿；重新生成不能动用户正在写的下一条。
    if (clearDraft) {
      updateConversation(conversation.id, (current) => ({ ...current, input: "" }));
    }
    return "queued";
  }

  // 供应商与模型必须可用；不可用时保留草稿，让用户先切换。
  const provider = resolveProvider(getAiInfo(), conversation.provider);
  const model = resolveModel(provider, conversation.model);
  if (provider === null || model === null || !provider.available) return "blocked";

  const conversationId = conversation.id;
  const sessionId = conversation.sessionId;
  const turnId = newLocalId("turn");
  const now = Date.now();

  // 先落占位轮次：命令在途时界面也能看到「正在启动」。
  const placeholder: ChatTurn = {
    id: turnId,
    runId: null,
    instruction,
    startedAtMs: now,
    endedAtMs: null,
    state: emptyState(),
    transportError: null,
  };
  sendingIds.add(conversationId);
  updateConversation(conversationId, (current) => ({
    ...current,
    // 首次发言自动起标题；已有自定义标题则保留。
    title:
      current.turns.length === 0 || isDefaultTitle(current.title)
        ? titleFromInstruction(instruction)
        : current.title,
    // 普通发送要清空草稿；重新生成不能动用户正在写的下一条。
    input: clearDraft ? "" : current.input,
    provider: provider.id,
    model,
    turns: [...current.turns, placeholder],
    updatedAtMs: now,
  }));

  try {
    // 前四个参数与旧 POST body 一一对应，命令层不再重新组织字段；
    // 上下文为空时 runApi 不会展开 attached_context 键，旧调用点行为不变。
    const snapshot = await startAiRun(instruction, sessionId, provider.id, model, attachedContext);
    // 服务端可能生成或规范化 session_id；后续轮次必须沿用同一个 ID。
    adoptServerSessionId(conversationId, snapshot.session_id);
    const initialState = applySnapshot(emptyState(), snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({
        ...turn,
        // run_id 从这一刻起成为事件桥的路由键。
        runId: snapshot.run_id,
        state: initialState,
        transportError: null,
      }),
      snapshot.updated_at_ms,
    );
    return "started";
  } catch (caught) {
    // 启动失败把轮次收敛为 failed，保留指令文本供用户重发。
    const message = describeError(caught);
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      state: { ...turn.state, status: "failed", error: message },
      transportError: message,
      // 请求根本没发出去，本地记下结束时刻，界面仍能显示耗时。
      endedAtMs: turn.endedAtMs ?? Date.now(),
    }));
    return "blocked";
  } finally {
    // 无论成功失败都要释放发送锁，否则会话会永久卡在「发送中」。
    sendingIds.delete(conversationId);
    commit();
  }
}

/**
 * 发送一条指令：先插入占位气泡，再换成服务端快照。
 *
 * 占位轮次必须同步插入，否则命令在途的几百毫秒里界面没有任何反馈。
 * 命令返回后按 run_id 与快照状态替换占位内容；失败时保留指令文本，
 * 用户可以直接重发而不必重新输入。
 */
// 这是把本地占位轮次写进仓库的唯一入口，后续变更全部来自命令返回与事件。
export async function sendAiInstruction(
  attachedContext?: AttachedContextItem[],
): Promise<"started" | "queued" | "blocked"> {
  const conversation = activeConversation();
  if (conversation === null) return "blocked";

  // 空输入直接忽略；其余护栏由 startTurn 统一判定。
  const instruction = conversation.input.trim();
  if (!instruction) return "blocked";

  return startTurn(conversation, instruction, attachedContext, true);
}

/**
 * 用某一轮的原始指令再跑一次，用于「重新生成」。
 *
 * 不清空草稿：用户可能已经在写另一条指令。旧轮次保留历史，
 * 新轮次追加在后面，界面能看到两版回答的差异。
 */
// 运行中直接拒绝而不是入队：重新生成是对某条回答的操作，排队后语义会漂移成
// 「稍后重发一条旧指令」，不如让界面提示稍后再试。
export async function regenerateAiTurn(turnId: string): Promise<boolean> {
  const conversation = activeConversation();
  if (conversation === null) return false;
  if (activeTurnOf(conversation) !== null) return false;
  const turn = conversation.turns.find((item) => item.id === turnId);
  if (turn === undefined || !turn.instruction.trim()) return false;
  return (await startTurn(conversation, turn.instruction, undefined, false)) === "started";
}

/**
 * 停止当前会话的 run；取消结果同样以服务端快照为准。
 *
 * 没有 run_id 时无法取消（启动请求还没返回），直接返回让启动流程自己收敛。
 * 取消失败只记录 transportError，不改状态：用户仍然可以再点一次。
 */
// 停止只对已有 run_id 的轮次有效：启动请求还在途时交给启动流程自己收敛。
export async function stopActiveAiRun(): Promise<void> {
  const conversation = activeConversation();
  if (conversation === null || stoppingIds.has(conversation.id)) return;
  // 会话内最多一个在途轮次，取到的那条就是本次要停的目标。
  const current = activeTurnOf(conversation);
  // 还没有 run id 时无法取消，回到「启动中」等命令返回即可。
  if (current === null || current.runId === null) return;

  const conversationId = conversation.id;
  const turnId = current.id;
  // 三个局部量先取出：await 之后 conversation 引用可能已经过期。
  const runId = current.runId;
  stoppingIds.add(conversationId);
  // 先提交一次，让按钮立刻显示「停止中」。
  commit();
  try {
    const snapshot = await cancelAiRun(runId);
    // 异步返回后重新查找：期间会话可能已被删除。
    const target = findConversation(conversationId)?.turns.find((turn) => turn.id === turnId);
    if (target === undefined) return;
    const nextState = applySnapshot(target.state, snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({ ...turn, state: nextState, transportError: null }),
      snapshot.updated_at_ms,
    );
  } catch (caught) {
    // 取消失败只提示，不把状态改成终态；用户可再点一次。
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      transportError: describeError(caught),
    }));
  } finally {
    stoppingIds.delete(conversationId);
    commit();
  }
}

/**
 * 恢复当前会话里第一条挂起的 run。
 *
 * 服务端恢复不是续跑旧 run，而是沿用 session_id / 指令 / 供应商新建一次 run，
 * 因此必须把轮次的 run_id 换成新值，否则后续事件会打到旧 run 上。
 * 只恢复第一条挂起轮次；会话内多条挂起时由用户先处理最早的一条。
 */
// 恢复按钮只在挂起轮次上出现；这里再按状态过滤一次，防止旧界面误触发。
export async function resumeSuspendedAiRun(): Promise<void> {
  const conversation = activeConversation();
  if (conversation === null || resumingIds.has(conversation.id)) return;
  // 只挑第一条挂起轮次：多条挂起时用户先处理最早的一条，
  // 避免一次点按连带重放多条指令。
  const suspended = conversation.turns.find(
    (turn) => turn.runId !== null && turn.state.status === "suspended",
  );
  if (suspended === undefined || suspended.runId === null) return;

  const conversationId = conversation.id;
  const turnId = suspended.id;
  const runId = suspended.runId;
  resumingIds.add(conversationId);
  commit();
  try {
    const snapshot = await resumeAiRun(runId);
    // 恢复可能换一个会话 id，先同步再写轮次。
    adoptServerSessionId(conversationId, snapshot.session_id);
    const target = findConversation(conversationId)?.turns.find((turn) => turn.id === turnId);
    if (target === undefined) return;
    const nextState = applySnapshot(target.state, snapshot);
    updateTurn(
      conversationId,
      turnId,
      (turn) => ({ ...turn, runId: snapshot.run_id, state: nextState, transportError: null }),
      snapshot.updated_at_ms,
    );
  } catch (caught) {
    // 恢复失败不改状态，保留「已挂起」，操作员可以再点一次。
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      transportError: describeError(caught),
    }));
  } finally {
    resumingIds.delete(conversationId);
    commit();
    // 恢复成功时新 run 已在活跃态，runNextQueued 会自行跳过；
    // 恢复失败且没有其它 run 时则继续消化队列，避免排队指令卡死。
    void runNextQueued(conversationId);
  }
}

/**
 * 清掉一条轮次的事件窗口过期提示；只影响界面，不改 run 状态。
 * 提示本身不是错误，清除时不需要重新拉快照。
 */
// 事件窗口过期只是提示，清掉它不需要回拉快照，也不改 run 状态。
export function clearResyncNotice(conversationId: string, turnId: string): void {
  const target = findConversation(conversationId)?.turns.find((turn) => turn.id === turnId);
  if (target === undefined || target.state.resyncNotice === null) return;
  updateTurn(conversationId, turnId, (turn) => ({
    ...turn,
    state: { ...turn.state, resyncNotice: null },
  }));
}
/**
 * 从指定会话的队列取出队首并启动；没有排队或暂时不能启动时返回 false。
 *
 * 由终态事件与挂起恢复的收尾调用：只有确认当前没有 run 在跑才取队首，
 * 否则队列会在「取出 → 发现忙 → 放回」之间空转并打乱用户排好的顺序。
 * 启动被拦截（供应商不可用等）时把文本放回队首，不静默吞掉用户指令。
 */
export async function runNextQueued(conversationId: string): Promise<boolean> {
  const conversation = findConversation(conversationId);
  if (conversation === null) return false;
  if (sendingIds.has(conversationId) || activeTurnOf(conversation) !== null) return false;

  const text = takeNextQueued(conversationId);
  if (text === null) return false;
  const result = await startTurn(conversation, text, undefined, false);
  if (result !== "blocked") return result === "started";

  // 放回队首并保持上限：失败不丢指令，用户能看到它还在排队。
  updateConversation(conversationId, (current) => ({
    ...current,
    queue: [text, ...current.queue].slice(0, AI_CHAT_QUEUE_LIMIT),
  }));
  return false;
}
