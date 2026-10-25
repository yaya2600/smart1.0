//! 屏幕监控的目标选择规则。
//!
//! 背景：会话列表按接入时间倒序，历史离线会话排在前面。若首次自动选中
//! 了离线会话，WebSocket 永远收不到帧，canvas 上只留下上一台机器的旧画面，
//! 表现就是「屏幕是死的」。这里把选择规则抽成纯函数，便于单测覆盖轮询时序。
//!
//! 2590 只有 Specter 认识，因此候选项还带 `streamable`：自动选择只会落到
//! 「在线且支持推流」的会话，绝不把别的家族推上前台再发一条无效命令。

/** 目标选择所需的会话最小字段。 */
export interface ScreenTargetOption {
  /** agent 短 id（8 位十六进制） */
  id: string;
  /** 心跳是否正常；只有在线会话才可能出画面 */
  active: boolean;
  /**
   * 是否支持 2590 实时屏幕流。
   *
   * 省略视为 true，兼容既有测试与调用方；屏幕页会显式传入能力判定结果。
   */
  streamable?: boolean;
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
 * 判断候选项是否可能出画面。
 *
 * `streamable` 缺省为 true：老调用方和只关心在线状态的测试不受影响。
 */
function isStreamable(option: ScreenTargetOption): boolean {
  return option.streamable !== false;
}

/**
 * 计算下一次应当选中的目标。
 *
 * 规则优先级：
 * 1. 用户手动选过 → 不改（尊重操作员意图）；
 * 2. 会话列表为空 → 不改；
 * 3. 尚未选择且有外部带入值 → 用外部值（即使是 Archon，也要停在该页展示能力提示）；
 * 4. 当前目标明确不支持推流 → 保留，让页面提示原因，不悄悄切到别的机器；
 * 5. 当前目标仍在线 → 不改（避免每 3 秒轮询把画面切走）；
 * 6. 存在「在线且支持推流」的会话 → 切到第一条；
 * 7. 没有可推流的在线会话 → 当前目标在列表时保留；否则不自动选中。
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
  if (current && !isStreamable(current)) return null;
  if (current?.active) return null;

  const preferred = options.find((option) => option.active && isStreamable(option));
  if (preferred) {
    return preferred.id === context.currentId ? null : preferred.id;
  }

  // 没有能推流的在线会话：保留已有选择；从未选择过时优先落到任意在线会话，
  // 因为 Archon / Demon / Phantom 仍可做 2510 单张截图，不能让屏幕页空着。
  if (current) return null;
  return options.find((option) => option.active)?.id
    ?? options.find(isStreamable)?.id
    ?? null;
}
