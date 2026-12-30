// 自绘标题栏：品牌区 + 标题栏主导航（会话总览 / 系统日志 / 系统设置）+ 静音 + AI 图标 + Windows 窗口三键。
// 整条标题栏加 data-tauri-drag-region 可拖拽移动窗口；左侧菜单栏已取消，导航收敛到标题栏。
import { useSyncExternalStore } from "react";
import type { Window as TauriWindow } from "@tauri-apps/api/window";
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
import { isAudioMuted, subscribeAudioMuted, toggleAudioMuted } from "./remote/rdp/audioMute";

/**
 * 当前窗口句柄：惰性获取，并在非 Tauri 环境下退化为 null。
 *
 * 惰性 import 的原因：`@tauri-apps/api/window` 的模块求值会读取 Tauri 内部桥，
 * 普通浏览器里 window.__TAURI_INTERNALS__ 不存在，顶层静态导入会让整页在加载阶段
 * 就抛错而白屏。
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
  { key: "overview", label: "会话总览", icon: IconList },
  { key: "logs", label: "系统日志", icon: IconLogs },
  { key: "settings", label: "系统设置", icon: IconSettingsIcon },
] as const;

/** 标题栏圆角图标按钮公共样式。 */
const TOOL_BTN =
  "inline-flex items-center justify-center w-7 h-7 border border-transparent rounded-md bg-transparent text-[var(--icon-quiet)] transition-colors hover:bg-surface-2 hover:border-line hover:text-text";

/**
 * 标题栏。
 * @param activeKey 当前高亮主导航键
 * @param onNavigate 点击主导航图标回调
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
  // 远程声音静音是全局开关：远程页、标题栏共用一份状态，落盘后重启仍保留。
  const audioMuted = useSyncExternalStore(subscribeAudioMuted, isAudioMuted);
  // 最小化：交给系统处理
  const minimize = async () => {
    void (await currentWindow())?.minimize();
  };
  // 最大化/还原：二态切换
  const toggleMaximize = async () => {
    void (await currentWindow())?.toggleMaximize();
  };
  // 关闭：默认销毁窗口并退出应用
  const close = async () => {
    void (await currentWindow())?.close();
  };

  return (
    <header
      className="relative z-50 flex-none flex items-center gap-3 h-[var(--titlebar-h)] pl-2.5 bg-surface"
      data-tauri-drag-region
    >
      {/* 品牌区：深蓝链环标记 + SmartLink 字标 */}
      <div className="flex items-center gap-[9px] flex-none" data-tauri-drag-region>
        <IconBrandMark className="size-[26px] flex-none rounded-[7px] shadow-[var(--shadow-brand)]" />
        <div className="flex flex-col gap-0.5" data-tauri-drag-region>
          <div className="flex items-center gap-1.5" data-tauri-drag-region>
            <span
              className="inline-flex items-baseline font-[var(--display)] text-[14.5px] font-bold leading-[1.15] tracking-[-0.02em] text-navy"
              data-tauri-drag-region
            >
              <span data-tauri-drag-region>Smart</span>
              <span className="text-primary font-bold tracking-[-0.02em]" data-tauri-drag-region>
                Link
              </span>
            </span>
          </div>
        </div>
      </div>

      <div className="ml-auto flex items-center h-full">
        {/* 应用级功能键：主导航 + 静音 + AI 面板，与系统窗口三键以细竖线分区 */}
        <div className="flex items-center gap-1.5 pr-2.5">
          {/* 主导航胶囊：极淡分组底把页面切换与右侧工具 / 窗口控制分出层级 */}
          <div className="inline-flex items-center gap-0.5 p-0.5 rounded-full bg-surface-2 border border-line">
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const active = item.key === activeKey;
              return (
                <button
                  key={item.key}
                  type="button"
                  className={cn(
                    "w-7 h-[22px] inline-flex items-center justify-center rounded-full border border-transparent bg-transparent text-[var(--icon-quiet)] transition-colors hover:bg-surface hover:text-text",
                    active &&
                      "bg-surface border-line text-primary shadow-[var(--shadow-1)] hover:bg-surface hover:text-primary",
                  )}
                  aria-label={item.label}
                  aria-current={active ? "page" : undefined}
                  title={item.label}
                  onClick={() => onNavigate(item.key)}
                >
                  <Icon className="size-4" />
                </button>
              );
            })}
          </div>
          <span className="w-px h-4 flex-none mx-0.5 bg-line-strong" aria-hidden="true" />
          <button
            type="button"
            className={cn(
              TOOL_BTN,
              audioMuted &&
                "bg-warning-soft border-[var(--amber-line-2)] text-warning hover:bg-[var(--amber-soft-2)] hover:border-[var(--amber-line-2)] hover:text-warning",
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
              "text-primary",
              aiOpen &&
                "bg-accent-soft border-accent-line text-accent-strong shadow-[0_1px_3px_var(--accent-tint)] hover:bg-[var(--blue-soft-2)] hover:border-primary hover:text-accent-strong",
            )}
            aria-label={aiOpen ? "收起智能助手" : "展开智能助手"}
            aria-pressed={aiOpen}
            title={aiOpen ? "收起智能助手（Ctrl+J）" : "展开智能助手（Ctrl+J）"}
            onClick={onToggleAi}
          >
            <IconPanelRight className="size-4" />
          </button>
        </div>
        <span className="w-px h-4 flex-none mr-1 bg-line-strong" aria-hidden="true" />
        {/* Windows 三键：与工具图标同高圆角，悬停不再出现整条长方形底色 */}
        <div className="flex items-center gap-0.5 pr-2">
          <button
            type="button"
            className="w-9 h-7 rounded-md grid place-items-center border-0 bg-transparent text-text-2 transition-colors hover:bg-surface-3 hover:text-text"
            aria-label="最小化窗口"
            onClick={minimize}
          >
            <IconWinMin className="i-14" />
          </button>
          <button
            type="button"
            className="w-9 h-7 rounded-md grid place-items-center border-0 bg-transparent text-text-2 transition-colors hover:bg-surface-3 hover:text-text"
            aria-label="最大化或还原窗口"
            onClick={toggleMaximize}
          >
            <IconWinMax className="i-12" />
          </button>
          <button
            type="button"
            className="w-9 h-7 rounded-md grid place-items-center border-0 bg-transparent text-text-2 transition-colors hover:bg-[var(--titlebar-close)] hover:text-[var(--danger-foreground)]"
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
