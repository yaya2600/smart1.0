//! 会话动作：发送、停止、恢复、确认与关闭提示。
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

import { titleFromInstruction } from "../chatState/index.ts";
import type { ChatTurn } from "../chatState/types.ts";
import type { RunSnapshot } from "../../aiRunTypes.ts";
import { applySnapshot } from "../runEvents.ts";
import { normalizeServerSessionId, resolveModel, resolveProvider } from "../runNormalize.ts";
import { cancelAiRun, resumeAiRun, startAiRun } from "../runApi.ts";
import { describeError, emptyState, isDefaultTitle, newLocalId } from "./model.ts";
import { updateConversation, updateTurn } from "./mutate.ts";
import {
  activeConversation,
  activeTurnOf,
  commit,
  dismissedTokens,
  findConversation,
  getAiInfo,
  getConversations,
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
 * 发送一条指令：先插入占位气泡，再换成服务端快照。
 *
 * 占位轮次必须同步插入，否则命令在途的几百毫秒里界面没有任何反馈。
 * 命令返回后按 run_id 与快照状态替换占位内容；失败时保留指令文本，
 * 用户可以直接重发而不必重新输入。
 */
// 这是把本地占位轮次写进仓库的唯一入口，后续变更全部来自命令返回与事件。
export async function sendAiInstruction(): Promise<void> {
  const conversation = activeConversation();
  if (conversation === null) return;

  // 空输入、重复提交、已有在途轮次都直接忽略，避免并发覆盖同一会话。
  const instruction = conversation.input.trim();
  if (!instruction || sendingIds.has(conversation.id)) return;
  if (activeTurnOf(conversation) !== null) return;

  // 供应商与模型必须可用；不可用时保留草稿，让用户先切换。
  const provider = resolveProvider(getAiInfo(), conversation.provider);
  const model = resolveModel(provider, conversation.model);
  if (provider === null || model === null || !provider.available) return;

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
    // 发送即清空草稿，避免重复提交同一条指令。
    input: "",
    provider: provider.id,
    model,
    turns: [...current.turns, placeholder],
    updatedAtMs: now,
  }));

  try {
    // 四个参数与旧 POST body 一一对应，命令层不再重新组织字段。
    const snapshot = await startAiRun(instruction, sessionId, provider.id, model);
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
  } catch (caught) {
    // 启动失败把轮次收敛为 failed，保留指令文本供用户重发。
    const message = describeError(caught);
    updateTurn(conversationId, turnId, (turn) => ({
      ...turn,
      state: { ...turn.state, status: "failed", error: message },
      transportError: message,
    }));
  } finally {
    // 无论成功失败都要释放发送锁，否则会话会永久卡在「发送中」。
    sendingIds.delete(conversationId);
    commit();
  }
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
 * 确认成功后用服务端快照接管；后续进展由事件推送继续推进。
 *
 * 先按 run_id 找到轮次，再清掉该会话的「已关闭」令牌：确认动作完成后
 * 弹窗必须重新可见，否则新的待确认请求会被旧的关闭标记挡住。
 */
// 确认的返回值是 run 快照，按 run_id 回填轮次即可，不需要会话 id。
export function confirmAiRunSnapshot(snapshot: RunSnapshot): void {
  for (const conversation of getConversations()) {
    const current = conversation.turns.find((turn) => turn.runId === snapshot.run_id);
    if (current === undefined) continue;
    // 确认完成后旧的「关闭弹窗」令牌失效，否则弹窗会被错误隐藏。
    dismissedTokens.delete(conversation.id);
    updateTurn(
      conversation.id,
      current.id,
      (turn) => ({ ...turn, state: applySnapshot(turn.state, snapshot), transportError: null }),
      snapshot.updated_at_ms,
    );
    // run_id 全局唯一，命中一条即可结束。
    return;
  }
}

/**
 * 关闭或重新打开当前会话的待确认弹窗；令牌只留内存，不进入 localStorage。
 * 传 null 表示重新打开（清掉关闭标记），传 token 表示关闭这一条。
 */
// 关闭标记按会话保存：一个会话的关闭不影响另一个会话的弹窗。
// 标记只留内存，刷新页面即恢复，属于纯界面偏好。
export function dismissAiPending(token: string | null): void {
  const conversation = activeConversation();
  if (conversation === null) return;
  dismissedTokens.set(conversation.id, token);
  commit();
}
