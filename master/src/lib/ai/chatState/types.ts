//! AI 对话的持久化数据结构；字段名即 localStorage 里的 JSON 键名。

import type { ChatRunState } from "../../aiRunTypes.ts";

/** 一轮对话在前端的完整状态：用户指令 + run 快照。 */
export interface ChatTurn {
  /** 前端本地 id；发送、删除都用它定位这一轮。 */
  id: string;
  /** 服务端 run id；启动失败或尚未返回时为 null。 */
  runId: string | null;
  /** 用户原始指令。 */
  instruction: string;
  /** 本地开始时间（Unix 毫秒），只用于界面显示。 */
  startedAtMs: number;
  /**
   * 本地结束时间（Unix 毫秒），只用于界面显示「用时 N 秒」。
   * 不参与状态机判定：执行中与旧缓存都是 null，界面据此决定是否显示耗时。
   */
  endedAtMs: number | null;
  /** 事件累积出的可渲染状态。 */
  state: ChatRunState;
  /** 请求失败原因，与 run 自身的 error 分开。 */
  transportError: string | null;
}

/** 一个独立会话：各自持有服务端 session_id、草稿、历史与模型选择。 */
export interface AiConversation {
  /** 本地会话 id；与服务端 session_id 分开，避免切换时混用。 */
  id: string;
  /** 服务端用来拼接模型上下文的会话 id。 */
  sessionId: string;
  /** 列表标题；首次发送时按指令自动生成。 */
  title: string;
  /** 未发送的输入框草稿。 */
  input: string;
  /** 按时间顺序保存的对话轮次。 */
  turns: ChatTurn[];
  /**
   * 运行中提交、等待自动发送的指令；先进先出。
   * 只保存文本，不保存附件：附件上下文属于「当下这一次发送」，
   * 跨轮次保留容易在用户不知情时重复带上。
   */
  queue: string[];
  /** 本会话选择的供应商 ID；null 表示使用服务端默认值。 */
  provider: string | null;
  /** 本会话选择的模型；null 表示使用该供应商的默认模型。 */
  model: string | null;
  /** 创建时间（Unix 毫秒），用于列表排序。 */
  createdAtMs: number;
  /** 最近一条消息的时间（Unix 毫秒），用于列表上的时间提示。 */
  updatedAtMs: number;
}

/** localStorage 中保存的完整对话快照（会话列表 + 当前会话 + 排队指令）。 */
export interface PersistedAiChat {
  /** 结构版本，当前固定为 AI_CHAT_STORAGE_VERSION。 */
  version: number;
  /** 当前选中的会话 id；恢复后直接回到离开前的会话。 */
  activeId: string;
  /** 所有会话，按创建时间从旧到新排列。 */
  conversations: AiConversation[];
}
