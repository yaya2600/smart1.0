// 会话总览视图偏好：列表视图（默认，现有表格）与主机卡片视图二选一。
// 仅存本地 localStorage，不涉及任何后端配置；读写失败时静默回落默认值。

/** 会话总览的展示形态。 */
export type OverviewView = "list" | "cards";

/** localStorage 键名：记录上次选择的会话总览视图。 */
export const OVERVIEW_VIEW_STORAGE_KEY = "smartlink.overview.view";

/** 把任意存储值归一成合法视图；非法值一律回退列表视图。 */
export function parseOverviewView(value: string | null): OverviewView {
  return value === "cards" ? "cards" : "list";
}

/** 读取持久化的视图偏好；隐私模式或存储不可用时回落列表视图。 */
export function loadOverviewView(): OverviewView {
  try {
    return parseOverviewView(window.localStorage.getItem(OVERVIEW_VIEW_STORAGE_KEY));
  } catch {
    return "list";
  }
}

/** 持久化视图偏好；写失败只丢记忆能力，不影响当前界面切换。 */
export function saveOverviewView(view: OverviewView): void {
  try {
    window.localStorage.setItem(OVERVIEW_VIEW_STORAGE_KEY, view);
  } catch {
    // 存储不可用时静默降级
  }
}
