//! 屏幕监控的目标选择规则。
//!
//! 背景：会话列表按接入时间倒序，历史离线会话排在前面。若首次自动选中
//! 了离线会话，WebSocket 永远收不到帧，canvas 上只留下上一台机器的旧画面，
//! 表现就是「屏幕是死的」。这里把选择规则抽成纯函数，便于单测覆盖轮询时序。

/** 目标选择所需的会话最小字段。 */
export interface ScreenTargetOption {
  /** agent 短 id（8 位十六进制） */
  id: string;
  /** 心跳是否正常；只有在线会话才可能出画面 */
  active: boolean;
}

/** 当前选择状态。 */
export interface ScreenTargetContext {
  /** 当前选中的 agent id；空串表示尚未选择 */
  currentId: string;
  /** 外部（会话列表 / 路由参数）带入的 agent id；只用于首次落位 */
  initialAgentId?: string;
  /** 用户是否手动选过目标；true 时任何自动切换都必须让位 */
  touched: boolean;
}

/**
 * 计算下一次应当选中的目标。
 *
 * 规则优先级：
 * 1. 用户手动选过 → 不改（尊重操作员意图）；
 * 2. 会话列表为空 → 不改；
 * 3. 尚未选择且有外部带入值 → 用外部值；
 * 4. 当前目标仍在线 → 不改（避免每 3 秒轮询把画面切走）；
 * 5. 存在在线会话 → 切到第一条在线会话；
 * 6. 一个在线会话都没有 → 当前目标不在列表时落到第一条，否则保留。
 *
 * @returns 需要切换时返回新 id；不需要切换时返回 null
 */
export function pickScreenTarget(
  options: readonly ScreenTargetOption[],
  context: ScreenTargetContext,
): string | null {
  if (context.touched || options.length === 0) return null;
  if (context.initialAgentId && !context.currentId) return context.initialAgentId;

  const current = options.find((option) => option.id === context.currentId);
  if (current?.active) return null;

  const preferred = options.find((option) => option.active);
  if (preferred) {
    return preferred.id === context.currentId ? null : preferred.id;
  }

  // 全部离线：保留已有选择；没有选择时落到第一条，至少能看到列表里有什么。
  return current ? null : (options[0]?.id ?? null);
}