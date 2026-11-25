//! 启动期状态核对：把本地持久化的「在途」轮次与后端真实状态对齐。
//!
//! ## 为什么需要这一层
//! 会话列表、轮次与状态都存在 localStorage 里，进程重启后前端会原样读回
//! 上次的 `running`。但后端重启时会把自己的内存态清空（数据库里的孤儿 run
//! 由启动扫描改成 `suspended`），两边的状态从此不再一致。
//! 前端若不主动回查，界面就会永远显示「执行中」，发送按钮也一直被
//! `activeTurnOf` 判成「有任务在跑」而锁死 —— 这正是「AI 对话发不出消息」的成因。
//!
//! ## 处理口径
//! - 有 runId 且非终态：向后端取一次快照，用服务端状态覆盖本地；
//!   服务端已无此 run（进程重启后必然如此）则把本地轮次收敛成失败。
//! - 无 runId 且非终态：启动命令没拿到 run_id 就中断了，无从恢复，直接标失败。
//! - 其它错误（断网、超时）：只写 transportError，保留原状态，让用户手动刷新重试。
//!
//! 本模块只在仓库初始化与用户点「刷新」时调用，不做轮询。

import { applySnapshot, isLiveStatus, isTerminal } from "../runEvents.ts";
import { getAiRun, isRunGoneError } from "../runApi.ts";
import type { ChatTurn } from "../chatState/types.ts";
import { describeError } from "./model.ts";
import { updateTurn } from "./mutate.ts";
import { commit, getConversations, sendingIds } from "./state.ts";

/** 服务端已无此 run 时写进轮次的失败文案。 */
const RUN_GONE_MESSAGE = "服务端已无此任务（进程可能重启过），请重新发送";

/** 启动命令没拿到 run_id 就中断时的失败文案。 */
const ORPHAN_MESSAGE = "启动过程中断，未取得任务编号，请重新发送";

/** 防重入标记；初始化与手动刷新可能同时触发核对。 */
let revalidateGuard = false;

/**
 * 判断一条轮次是否需要向后端核对。
 *
 * 两种来源：
 * - 有 runId 且状态仍算活跃（排队/执行）—— 必须问后端要真实状态；
 * - 没有 runId 且状态非终态 —— 启动命令中断留下的占位轮次，无从恢复，直接标失败。
 * 已挂起与已终态的轮次不查：后端不会自己从挂起变成别的状态。
 */
function isPendingTurn(turn: ChatTurn): boolean {
  return turn.runId === null ? !isTerminal(turn.state.status) : isLiveStatus(turn.state.status);
}

/**
 * 把一条轮次收敛为失败终态。
 *
 * 只写状态与错误文案，不动 runId：留着旧 runId 便于排查，且该轮次已是终态，
 * 不会再被事件桥当作活跃任务路由。
 */
function failTurn(conversationId: string, turn: ChatTurn, message: string): void {
  updateTurn(conversationId, turn.id, (current) => ({
    ...current,
    state: { ...current.state, status: "failed", error: message },
    transportError: message,
    // 核对失败在本地收尾，同样要有结束时刻供界面显示耗时。
    endedAtMs: current.endedAtMs ?? Date.now(),
  }));
}

/**
 * 核对所有恢复出来的在途轮次。
 *
 * 并发安全：整轮核对只允许一个在途实例；单条失败不影响其它轮次。
 * 全部处理完后统一 `commit` 一次，让界面与 localStorage 同时收敛。
 */
export async function revalidateRestoredTurns(): Promise<void> {
  if (revalidateGuard) return;

  // 先收集目标：await 期间会话列表可能被用户改动（新建、切换、删除），
  // 因此不在收集阶段改动任何状态，落地前一律按 id 重新查找。
  const targets: Array<{ conversationId: string; turn: ChatTurn }> = [];
  for (const conversation of getConversations()) {
    // 正在发送的会话有真实请求在途，它的占位轮次不能当孤儿处理。
    if (sendingIds.has(conversation.id)) continue;
    for (const turn of conversation.turns) {
      if (isPendingTurn(turn)) targets.push({ conversationId: conversation.id, turn });
    }
  }
  if (targets.length === 0) return;

  revalidateGuard = true;
  try {
    for (const { conversationId, turn } of targets) {
      // 没有 runId 说明启动命令在拿到任务编号前就断了，本地无从恢复。
      if (turn.runId === null) {
        failTurn(conversationId, turn, ORPHAN_MESSAGE);
        continue;
      }

      try {
        // 取全量快照：本地 lastSeq 之外的事件会按 seq 去重后补齐。
        const snapshot = await getAiRun(turn.runId);
        updateTurn(
          conversationId,
          turn.id,
          (current) => ({
            ...current,
            // 快照比本地权威：状态、最终文本都以服务端为准。
            state: applySnapshot(current.state, snapshot),
            transportError: null,
          }),
          snapshot.updated_at_ms,
        );
      } catch (caught) {
        if (isRunGoneError(caught)) {
          // 进程重启后内存态消失，数据库里的孤儿 run 已被启动扫描改成 suspended；
          // 前端这一侧直接收敛为失败，用户重发即可，不再卡在「执行中」。
          failTurn(conversationId, turn, RUN_GONE_MESSAGE);
          continue;
        }
        // 断网、超时等暂时性错误：保留原状态，只提示，用户可手动刷新重试。
        updateTurn(conversationId, turn.id, (current) => ({
          ...current,
          transportError: describeError(caught),
        }));
      }
    }
  } finally {
    revalidateGuard = false;
    commit();
  }
}

/** 判断核对是否在途；仅测试与诊断使用。 */
export function isRevalidating(): boolean {
  return revalidateGuard;
}
