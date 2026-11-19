//! AI 对话仓库对外暴露的快照类型；只描述数据结构，不含逻辑。

import type { AiStatus, RunStatus } from "../../aiRunTypes.ts";
import type { ChatTurn } from "../chatState/types.ts";

/** 会话列表里展示的摘要；不把完整历史复制给侧栏，避免无谓重渲染。 */
export interface AiConversationSummary {
  /** 本地会话 id。 */
  id: string;
  /** 自动生成的标题。 */
  title: string;
  /** 会话选择的供应商 ID；null 表示跟随服务端默认值。 */
  provider: string | null;
  /** 会话选择的模型；null 表示跟随供应商默认值。 */
  model: string | null;
  /** 最近消息时间（Unix 毫秒）。 */
  updatedAtMs: number;
  /** 最近一轮状态；没有消息时为 null。 */
  status: RunStatus | null;
  /** 是否有 run 正在执行。 */
  running: boolean;
  /** 是否有危险动作等待确认。 */
  waitingConfirm: boolean;
  /** 启动请求是否仍在路上；此时还没有 run id。 */
  sending: boolean;
}

/** 组件订阅的完整界面快照；对象只在状态变化时整体替换。 */
export interface AiChatSnapshot {
  /** 所有会话摘要，按创建时间从新到旧排列。 */
  conversations: AiConversationSummary[];
  /** 当前选中的会话 id。 */
  activeId: string;
  /** 当前会话在 Rust 侧的 session_id；蒸馏接口用它定位历史。 */
  sessionId: string;
  /** 当前会话标题。 */
  title: string;
  /** 当前会话的历史与对话轮次。 */
  turns: ChatTurn[];
  /** 当前会话的输入框草稿。 */
  input: string;
  /** 当前会话的启动请求进行中。 */
  sending: boolean;
  /** 当前会话的停止请求进行中。 */
  stopping: boolean;
  /** 当前会话的挂起恢复请求进行中。 */
  resuming: boolean;
  /** 当前会话选择的供应商 ID；null 表示使用服务端默认值。 */
  provider: string | null;
  /** 当前会话选择的模型；null 表示使用供应商默认值。 */
  model: string | null;
  /** Rust 侧 AI 可用性与供应商目录；null 表示尚未读到。 */
  aiInfo: AiStatus | null;
  /** 读取 AI 状态失败的原因。 */
  statusError: string | null;
  /** 是否正在读取 AI 状态。 */
  statusLoading: boolean;
  /** 当前会话里被用户临时关闭的确认令牌；只存内存，刷新后重新弹出。 */
  dismissedToken: string | null;
}

/** 订阅回调；返回值用于取消订阅。 */
export type AiChatUnsubscribe = () => void;
