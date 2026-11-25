//! 思考区展开态的进程内记忆：按轮次 id 记住用户最后一次选择。
//!
//! 只放模块级 Map，不落 localStorage —— 这是纯界面偏好，重启后回到默认
//! （流式中展开、历史轮次折叠）即可，不污染持久化数据。

/** 记忆条目上限；超限按插入顺序淘汰最早的一条，防止长会话把 Map 撑大。 */
const MAX_ENTRIES = 500;

const expansionByTurn = new Map<string, boolean>();

/** 读取某轮的展开态；没有记录返回 null，由组件决定默认值。 */
export function readReasoningExpansion(turnId: string): boolean | null {
  const value = expansionByTurn.get(turnId);
  return value === undefined ? null : value;
}

/** 记录用户对某轮展开态的选择。 */
export function writeReasoningExpansion(turnId: string, open: boolean): void {
  expansionByTurn.set(turnId, open);
  if (expansionByTurn.size <= MAX_ENTRIES) return;
  const oldest = expansionByTurn.keys().next().value;
  if (oldest !== undefined) expansionByTurn.delete(oldest);
}

/** 清空记忆；测试与切换会话时使用。 */
export function clearReasoningExpansion(): void {
  expansionByTurn.clear();
}
