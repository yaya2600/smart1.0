// 会话蒸馏弹窗的公共类型。
//
// 这个文件只放「跨层共享的形状」：弹窗入参和加载阶段。
// 之所以单独抽出来，是因为组件、状态钩子和请求封装三处都要用到它们，
// 放在任一实现文件里都会造成循环引用。
//
// 边界约定：
// 1. 类型里不带任何函数实现，保证可以被纯类型导入（`import type`）；
// 2. `AiDistillDialogProps` 的字段含义即外部契约，改名会波及对话页；
// 3. 候选条目的类型直接复用知识库模块，避免出现两套结构定义。

import type { NewKnowledge } from "../../knowledgeApi";

/**
 * 弹窗加载阶段。
 *
 * - `loading`：蒸馏请求在途，界面只显示进度提示；
 * - `ready`：拿到候选（可能是空数组），界面显示勾选列表或空态；
 * - `error`：请求失败，界面显示原因并给出「重试」按钮。
 *
 * 没有 `saving` 阶段：保存是独立状态位，只在 `ready` 之上叠加，
 * 这样保存失败时不会丢掉已经拿到的候选列表。
 */
export type LoadPhase = "loading" | "ready" | "error";

/** 蒸馏弹窗入参；由 AI 对话页在打开弹窗时传入，弹窗内部不再回调改值。 */
export interface AiDistillDialogProps {
  /** 要蒸馏的会话 ID；由模块级仓库持有，切页后仍是同一个值。 */
  sessionId: string;
  /** 当前会话选择的供应商；null 表示由 Rust 侧取默认供应商。 */
  provider: string | null;
  /** 当前会话选择的模型；null 表示由供应商取默认模型。 */
  model: string | null;
  /** 关闭弹窗；不会保存任何内容，也不影响内存里的候选。 */
  onClose: () => void;
}

/** 候选条目类型别名：语义上它就是「尚未入库的知识」，用原名会误导读代码的人。 */
export type DistillCandidate = NewKnowledge;
