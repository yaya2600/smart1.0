//! AI 对话仓库的对外出口。
//!
//! 实现按职责拆在本目录：状态（`state`）、写入通道（`mutate`）、事件桥
//! （`bridge`）、生命周期（`lifecycle`）、会话动作（`actions`）、列表动作
//! （`conversations`）、持久化（`persist`）。
//!
//! 本文件只做 re-export，`../aiChatStore.ts` 再转出一层，页面与弹窗的
//! import 路径保持不变。

export type { AiChatSnapshot, AiChatUnsubscribe, AiConversationSummary } from "./types.ts";

// 快照读取与订阅：组件通过 useSyncExternalStore 使用这两个函数。
export { getAiChatSnapshot, subscribeAiChat } from "./state.ts";

// 生命周期：首次挂载读状态并建立事件桥。
export { ensureAiChatStarted, refreshAiStatus } from "./lifecycle.ts";

// 会话动作：发送、停止、恢复。
export {
  clearResyncNotice,
  regenerateAiTurn,
  resumeSuspendedAiRun,
  runNextQueued,
  sendAiInstruction,
  stopActiveAiRun,
} from "./actions.ts";

// 排队指令：入队由发送路径内部完成，这里只导出界面操作与清空。
export { clearQueue, moveQueued, removeQueued } from "./queue.ts";

// 列表动作：草稿、供应商/模型、新建、切换、删除、重命名。
export {
  appendAiChatInput,
  deleteAiConversation,
  renameAiConversation,
  setAiChatInput,
  setConversationModel,
  setConversationProvider,
  startNewAiConversation,
  switchAiConversation,
} from "./conversations.ts";
