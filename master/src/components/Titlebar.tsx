// 自绘标题栏：一体化中性外壳，三分式布局（左品牌 + 中分段主导航 + 右工具与窗口三键）。
// 整条标题栏挂 data-tauri-drag-region 可拖拽移动窗口；所有交互控件严格保持 28px 高、6px 圆角。
import { useEffect, useState, useSyncExternalStore } from "react";
import type { Window as TauriWindow } from "@tauri-apps/api/window";
import { Moon, Sun } from "lucide-react";
import {
  IconBrandMark,
  IconList,
  IconLogs,
  IconPanelRight,
  IconSettingsIcon,
  IconVolume,
  IconVolumeMuted,
  IconWinClose,
  IconWinMax,
  IconWinMin,
} from "./icons";
import { cn } from "../lib/utils";
import {
  THEME_CHANGE_EVENT,
  applyTheme,
  loadTheme,
  resolveTheme,
  saveTheme,
  systemPrefersDark,
  type ResolvedTheme,
} from "../lib/theme";
import { isAudioMuted, subscribeAudioMuted, toggleAudioMuted } from "./remote/rdp/audioMute";

/**
 * 当前窗口句柄：惰性获取，并在非 Tauri 环境下退化为 null。
 *
 * 惰性 import 的原因：`@tauri-apps/api/window` 的模块求值会读取 Tauri 内部桥，
 * 普通浏览器里 window.__TAURI_INTERNALS__ 不存在，顶层静态导入会让整页在加载阶段白屏。
 */
async function currentWindow(): Promise<TauriWindow | null> {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  if (!internals) {
    return null;
  }
  const mod = await import("@tauri-apps/api/window");
  return mod.getCurrentWindow();
}

/** 标题栏主导航项：key 与 App 的路由键一致。 */
const NAV_ITEMS = [
  { key: "overview", label: "会话总览", shortLabel: "总览", icon: IconList },
  { key: "logs", label: "系统日志", shortLabel: "日志", icon: IconLogs },
  { key: "settings", label: "系统设置", shortLabel: "设置", icon: IconSettingsIcon },
] as const;

/** 标题栏右侧无边框透明工具按钮样式（常态无框，悬停轻底，统一 6px 圆角）。 */
const TOOL_BTN =
  "inline-flex items-center justify-center size-7 border border-transparent rounded-sm bg-transparent text-text-2 transition-colors hover:bg-surface-3 hover:text-text";

/**
 * 标题栏。
 * @param activeKey 当前高亮主导航键
 * @param onNavigate 点击主导航回调
 * @param aiOpen 右侧 AI 面板当前是否展开
 * @param onToggleAi 切换 AI 面板开合
 */
export function Titlebar({
  activeKey,
  onNavigate,
  aiOpen,
  onToggleAi,
}: {
  activeKey: string;
  onNavigate: (key: string) => void;
  aiOpen: boolean;
  onToggleAi: () => void;
}) {
  const audioMuted = useSyncExternalStore(subscribeAudioMuted, isAudioMuted);
  const [resolvedTheme, setResolvedTheme] = useState<ResolvedTheme>(() =>
    resolveTheme(loadTheme(), systemPrefersDark()),
  );

  // 同步外部（如设置页或系统主题）发起的明暗切换，保证标题栏图标始终准确。
  useEffect(() => {
    const sync = () => setResolvedTheme(resolveTheme(loadTheme(), systemPrefersDark()));
    window.addEventListener(THEME_CHANGE_EVENT, sync);
    return () => window.removeEventListener(THEME_CHANGE_EVENT, sync);
  }, []);

  const toggleTheme = () => {
    const next = resolvedTheme === "dark" ? "light" : "dark";
    saveTheme(next);
    setResolvedTheme(applyTheme(next));
  };

  const minimize = async () => {
    void (await currentWindow())?.minimize();
  };
  const toggleMaximize = async () => {
    void (await currentWindow())?.toggleMaximize();
  };
  const close = async () => {
    void (await currentWindow())?.close();
  };

  return (
    <header
      className="relative z-50 flex-none grid grid-cols-[1fr_auto_1fr] items-center h-[var(--titlebar-h)] pl-3 bg-background select-none"
      data-tauri-drag-region
    >
      {/* 左区：克制单色品牌区 */}
      <div className="flex items-center gap-2 min-w-0" data-tauri-drag-region>
        <IconBrandMark className="size-[22px] flex-none rounded-[5px] shadow-[var(--shadow-brand)]" />
        <span
          className="font-[var(--display)] text-[13.5px] font-semibold leading-none tracking-[-0.015em] text-text truncate"
          data-tauri-drag-region
        >
          SmartLink
        </span>
      </div>

      {/* 中区：三分式居中分段主导航（6px 圆角，窄屏自动收敛为纯图标） */}
      <nav
        className="inline-flex items-center gap-0.5 p-0.5 rounded-[7px] bg-surface-3/80 border border-line"
        aria-label="主导航"
      >
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const active = item.key === activeKey;
          return (
            <button
              key={item.key}
              type="button"
              className={cn(
                "h-6 px-2.5 inline-flex items-center justify-center gap-1.5 rounded-[5px] border border-transparent text-xs font-medium transition-colors",
                active
                  ? "bg-surface border-line text-text shadow-[var(--shadow-1)]"
                  : "bg-transparent text-text-2 hover:text-text",
              )}
              aria-label={item.label}
              aria-current={active ? "page" : undefined}
              title={item.label}
              onClick={() => onNavigate(item.key)}
            >
              <Icon className={cn("size-3.5 shrink-0", active ? "text-primary" : "text-text-3")} />
              <span className="max-[640px]:hidden">{item.shortLabel}</span>
            </button>
          );
        })}
      </nav>

      {/* 右区：应用工具键（主题 / 静音 / AI）+ 细竖分隔线 + Windows 三键 */}
      <div className="ml-auto flex items-center h-full">
        <div className="flex items-center gap-1 pr-2">
          <button
            type="button"
            className={TOOL_BTN}
            aria-label={resolvedTheme === "dark" ? "切换到浅色主题" : "切换到深色主题"}
            title={resolvedTheme === "dark" ? "切换到浅色主题" : "切换到深色主题"}
            onClick={toggleTheme}
          >
            {resolvedTheme === "dark" ? <Sun className="size-4" /> : <Moon className="size-4" />}
          </button>
          <button
            type="button"
            className={cn(
              TOOL_BTN,
              audioMuted &&
                "bg-warning-soft text-warning hover:bg-warning-soft hover:text-warning",
            )}
            aria-label={audioMuted ? "取消静音" : "静音远程声音"}
            aria-pressed={audioMuted}
            title={audioMuted ? "取消静音" : "静音远程声音"}
            onClick={toggleAudioMuted}
          >
            {audioMuted ? <IconVolumeMuted className="i-16" /> : <IconVolume className="i-16" />}
          </button>
          <button
            type="button"
            className={cn(
              TOOL_BTN,
              aiOpen
                ? "bg-accent-soft text-primary hover:bg-accent-soft hover:text-primary"
                : "text-text-2",
            )}
            aria-label={aiOpen ? "收起智能助手" : "展开智能助手"}
            aria-pressed={aiOpen}
            title={aiOpen ? "收起智能助手（Ctrl+J）" : "展开智能助手（Ctrl+J）"}
            onClick={onToggleAi}
          >
            <IconPanelRight className="size-4" />
          </button>
        </div>
        <span className="w-px h-3.5 flex-none mr-1.5 bg-line-strong" aria-hidden="true" />
        <div className="flex items-center gap-0.5 pr-1.5">
          <button
            type="button"
            className="w-8 h-7 rounded-sm grid place-items-center border-0 bg-transparent text-text-2 transition-colors hover:bg-surface-3 hover:text-text"
            aria-label="最小化窗口"
            onClick={minimize}
          >
            <IconWinMin className="i-14" />
          </button>
          <button
            type="button"
            className="w-8 h-7 rounded-sm grid place-items-center border-0 bg-transparent text-text-2 transition-colors hover:bg-surface-3 hover:text-text"
            aria-label="最大化或还原窗口"
            onClick={toggleMaximize}
          >
            <IconWinMax className="i-12" />
          </button>
          <button
            type="button"
            className="w-8 h-7 rounded-sm grid place-items-center border-0 bg-transparent text-text-2 transition-colors hover:bg-[var(--titlebar-close)] hover:text-[var(--danger-foreground)]"
            aria-label="关闭窗口"
            onClick={close}
          >
            <IconWinClose className="i-14" />
          </button>
        </div>
      </div>
    </header>
  );
}
