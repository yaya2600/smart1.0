/**
 * 外观主题状态：light / dark / system 三档偏好、解析、持久化与 DOM 应用。
 *
 * 主题偏好落在 localStorage 的 `ui.theme.v1`，默认跟随系统；
 * 实际生效主题写到 `<html data-theme="...">`，由 index.css 的深色主题覆盖层接管。
 * 入口在首次渲染前调用 applyTheme/installThemeSync，设置页只负责 saveTheme + applyTheme。
 */

/** 主题偏好：显式浅色 / 显式深色 / 跟随系统。 */
export type ThemePreference = "light" | "dark" | "system";
/** 实际生效的主题：只有浅色与深色两档。 */
export type ResolvedTheme = "light" | "dark";

/** localStorage 键名；版本化，避免与旧实验键互相覆盖。 */
export const THEME_STORAGE_KEY = "ui.theme.v1";
/** 首次启动默认跟随系统。 */
export const DEFAULT_THEME: ThemePreference = "system";
/** 主题解析结果变化时在 window 上派发的事件名，供 xterm 等非 CSS 渲染层同步配色。 */
export const THEME_CHANGE_EVENT = "smartlink:theme-change";

/** 系统深浅色媒体查询文案；集中一处，避免各处手写拼错。 */
const DARK_MEDIA_QUERY = "(prefers-color-scheme: dark)";

/** 合法偏好列表；界面选项顺序与校验共用同一份。 */
export const THEME_PREFERENCES: readonly ThemePreference[] = ["light", "dark", "system"];

/** 类型守卫：外部字符串或损坏数据只认三档合法值。 */
export function isThemePreference(value: unknown): value is ThemePreference {
  return value === "light" || value === "dark" || value === "system";
}

/** 读取主题偏好；存储缺失、读失败或非法值统一回落默认值（跟随系统）。 */
export function loadTheme(): ThemePreference {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    return isThemePreference(raw) ? raw : DEFAULT_THEME;
  } catch {
    return DEFAULT_THEME;
  }
}

/** 保存主题偏好并返回规范化后的值；存储不可用时静默降级，不阻断切换。 */
export function saveTheme(theme: ThemePreference): ThemePreference {
  const next = isThemePreference(theme) ? theme : DEFAULT_THEME;
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, next);
  } catch {
    // localStorage 被禁用时只在本次会话内生效，界面仍可正常切换。
  }
  return next;
}

/** 把偏好与系统明暗解析成实际主题；显式选择优先于系统。 */
export function resolveTheme(preference: ThemePreference, prefersDark: boolean): ResolvedTheme {
  if (preference === "light" || preference === "dark") return preference;
  return prefersDark ? "dark" : "light";
}

/** 读取系统当前是否偏好深色；没有 matchMedia 的环境按浅色处理。 */
export function systemPrefersDark(): boolean {
  try {
    return (
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia(DARK_MEDIA_QUERY).matches
    );
  } catch {
    return false;
  }
}

/**
 * 把主题写到 `<html data-theme>` 并返回实际生效值。
 * prefersDark 可由调用方传入（便于在入口与测试里复用同一次 matchMedia 结果），
 * 省略时实时读取系统设置。
 */
export function applyTheme(
  preference: ThemePreference,
  prefersDark: boolean = systemPrefersDark(),
): ResolvedTheme {
  const resolved = resolveTheme(preference, prefersDark);
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = resolved;
  }
  if (typeof window !== "undefined" && typeof window.dispatchEvent === "function") {
    try {
      window.dispatchEvent(
        new CustomEvent(THEME_CHANGE_EVENT, { detail: { preference, resolved } }),
      );
    } catch {
      // 极简测试环境没有 CustomEvent 时忽略通知，不影响 dataset 已写入。
    }
  }
  return resolved;
}

/**
 * 监听系统深浅色变化：当前偏好为 system 时自动跟随，返回解绑函数。
 * 入口首次渲染前调用一次；手动切换由设置页直接 saveTheme + applyTheme。
 */
export function installThemeSync(): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  let media: MediaQueryList;
  try {
    media = window.matchMedia(DARK_MEDIA_QUERY);
  } catch {
    return () => {};
  }
  const onChange = (event: MediaQueryListEvent) => {
    if (loadTheme() === "system") {
      applyTheme("system", event.matches);
    }
  };
  if (typeof media.addEventListener === "function") {
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }
  // 老版本 WebView 只有已弃用的 addListener/removeListener，做兼容兜底。
  if (typeof media.addListener === "function") {
    media.addListener(onChange);
    return () => media.removeListener(onChange);
  }
  return () => {};
}
