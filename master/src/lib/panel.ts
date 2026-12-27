/**
 * 右侧 AI 面板的持久化状态。
 *
 * 面板宽度、展开态、全屏态、活动条高度都落在 localStorage 的 `ui.aiPanel.v2` 里；
 * 前端任何组件要读面板状态都走本模块，避免各页面自己拼 key。
 */

/** localStorage 键名；v3 起默认收起 AI 面板，主工作区优先。 */
export const AI_PANEL_STORAGE_KEY = "ui.aiPanel.v3";
/** 上一版键名：仅用于首次迁移保留用户自定义的宽度和活动条高度。 */
const AI_PANEL_LEGACY_STORAGE_KEY = "ui.aiPanel.v2";

/** 默认宽度 240 px：用户要求右侧只留窄栏，主工作区优先。 */
export const AI_PANEL_DEFAULT_WIDTH = 240;
/** 舒适宽度档 380 px：多步工具轨迹与代码块阅读更从容（WP-2.2）。 */
export const AI_PANEL_COMFORT_WIDTH = 380;
/** 在 240 / 380 两档间切换的判定中点。 */
const AI_PANEL_WIDTH_MIDPOINT = Math.round((AI_PANEL_DEFAULT_WIDTH + AI_PANEL_COMFORT_WIDTH) / 2);
/** 最窄 200 px：再窄工具卡片标题就换行，失去可读性。 */
export const AI_PANEL_MIN_WIDTH = 200;
/** 最宽 720 px：再宽就接近全屏，用户应改用全屏态而不是继续拖。 */
export const AI_PANEL_MAX_WIDTH = 720;

/** 在默认 240 px 与舒适 380 px 两档间切换的目标宽度。 */
export function nextAiPanelWidth(currentWidth: number): number {
  return currentWidth < AI_PANEL_WIDTH_MIDPOINT ? AI_PANEL_COMFORT_WIDTH : AI_PANEL_DEFAULT_WIDTH;
}

/** 活动条收起高度 28 px，只显示一行状态。 */
export const AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED = 28;
/** 活动条展开高度 160 px，能看到三四条工具调用。 */
export const AI_PANEL_ACTIVITY_HEIGHT_EXPANDED = 160;

/** 面板全屏态下的子页签。 */
export type AiPanelTab = "chat" | "overview" | "memory";

/** 面板状态；所有字段都可持久化。 */
export interface AiPanelState {
  /** 是否展开；false 时面板整块不渲染、不占宽度。 */
  open: boolean;
  /** 是否全屏（盖住主工作区）。 */
  fullscreen: boolean;
  /** 展开宽度，单位 px，落在 [MIN, MAX]。 */
  width: number;
  /** 活动条高度，单位 px，只取收起 / 展开两档。 */
  activityHeight: number;
  /** 上次停留的全屏子页签；重开面板/重启后恢复。 */
  activeTab: AiPanelTab;
}

/** 首次启动的默认状态：默认收起（主工作区铺满），点标题栏星标或 Ctrl+J 随时展开。 */
export const AI_PANEL_DEFAULT_STATE: AiPanelState = {
  open: false,
  fullscreen: false,
  width: AI_PANEL_DEFAULT_WIDTH,
  activityHeight: AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
  activeTab: "chat",
};

/** 把宽度夹进合法区间；非有限值回落默认宽度。 */
function clampWidth(width: number): number {
  if (!Number.isFinite(width)) return AI_PANEL_DEFAULT_WIDTH;
  return Math.min(AI_PANEL_MAX_WIDTH, Math.max(AI_PANEL_MIN_WIDTH, Math.round(width)));
}

/** 只接受两档活动条高度，其余一律按收起处理。 */
function normalizeActivityHeight(height: number): number {
  return height === AI_PANEL_ACTIVITY_HEIGHT_EXPANDED
    ? AI_PANEL_ACTIVITY_HEIGHT_EXPANDED
    : AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED;
}

/** 只接受已知页签名，其余一律回落到对话页。 */
function normalizeActiveTab(tab: unknown): AiPanelTab {
  return tab === "overview" || tab === "memory" ? tab : "chat";
}

/** 读面板状态；localStorage 缺失或内容损坏时回落默认值。 */
export function loadAiPanelState(): AiPanelState {
  try {
    const raw = window.localStorage.getItem(AI_PANEL_STORAGE_KEY);
    if (!raw) {
      // 从 v2 迁移：保留宽度与活动条高度，但按 v3 默认收起面板把空间让给工作台。
      const legacyRaw = window.localStorage.getItem(AI_PANEL_LEGACY_STORAGE_KEY);
      if (legacyRaw) {
        const legacy = JSON.parse(legacyRaw) as Partial<AiPanelState>;
        return {
          ...AI_PANEL_DEFAULT_STATE,
          width: clampWidth(
            typeof legacy.width === "number" ? legacy.width : AI_PANEL_DEFAULT_WIDTH,
          ),
          activityHeight: normalizeActivityHeight(
            typeof legacy.activityHeight === "number"
              ? legacy.activityHeight
              : AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
          ),
        };
      }
      return { ...AI_PANEL_DEFAULT_STATE };
    }
    const parsed = JSON.parse(raw) as Partial<AiPanelState>;
    return {
      open: typeof parsed.open === "boolean" ? parsed.open : AI_PANEL_DEFAULT_STATE.open,
      fullscreen: parsed.fullscreen === true,
      width: clampWidth(typeof parsed.width === "number" ? parsed.width : AI_PANEL_DEFAULT_WIDTH),
      activityHeight: normalizeActivityHeight(
        typeof parsed.activityHeight === "number"
          ? parsed.activityHeight
          : AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
      ),
      activeTab: normalizeActiveTab(parsed.activeTab),
    };
  } catch {
    return { ...AI_PANEL_DEFAULT_STATE };
  }
}

/** 合并写入面板状态并返回最新值；写盘失败不影响内存中的返回值。 */
export function saveAiPanelState(patch: Partial<AiPanelState>): AiPanelState {
  const next: AiPanelState = {
    ...loadAiPanelState(),
    ...patch,
  };
  next.width = clampWidth(next.width);
  next.activityHeight = normalizeActivityHeight(next.activityHeight);
  next.activeTab = normalizeActiveTab(next.activeTab);
  try {
    window.localStorage.setItem(AI_PANEL_STORAGE_KEY, JSON.stringify(next));
  } catch {
    // localStorage 被禁用时按会话内状态继续，不阻断界面。
  }
  return next;
}
