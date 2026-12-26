// 自绘标题栏：窄屏汉堡 + 品牌区 + Windows 窗口三键。
// 逐段对照 pic/index.html 原型 header.titlebar（原型 body 第 21-46 行）复刻：
//   顺序 nav-toggle → brand → titlebar-actions(win-controls)。
// 窗口控制走 Tauri window API；整条标题栏加 data-tauri-drag-region 可拖拽移动窗口。
import { useSyncExternalStore } from "react";
import type { Window as TauriWindow } from "@tauri-apps/api/window";
import {
  IconAi,
  IconBrandMark,
  IconMenu,
  IconVolume,
  IconVolumeMuted,
  IconWinClose,
  IconWinMax,
  IconWinMin,
} from "./icons";
import { isAudioMuted, subscribeAudioMuted, toggleAudioMuted } from "./remote/rdp/audioMute";

/**
 * 当前窗口句柄：惰性获取，并在非 Tauri 环境下退化为 null。
 * Tauri 只在生产窗口内注入 window.__TAURI_INTERNALS__，纯浏览器联调
 * （pnpm dev / Playwright 截图）时直接调用 getCurrentWindow() 会抛
 * "Cannot read properties of undefined (reading 'metadata')"，因此先探测再取。
 */
/**
 * 当前窗口句柄；非 Tauri 环境下返回 null，让按钮退化为空操作。
 *
 * 惰性 import 的原因：`@tauri-apps/api/window` 的模块求值会读取 Tauri 内部桥，
 * 普通浏览器里 window.__TAURI_INTERNALS__ 不存在，顶层静态导入会让整页在加载阶段
 * 就抛 "Cannot read properties of undefined (reading 'invoke')" 而白屏。
 */
async function currentWindow(): Promise<TauriWindow | null> {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  if (!internals) {
    return null;
  }
  const mod = await import("@tauri-apps/api/window");
  return mod.getCurrentWindow();
}

/**
 * 窄屏汉堡按钮：仅在 820px 以下断点由 CSS 显示（.nav-toggle 默认 display:none）。
 * @param onToggleNav 打开/收起侧边导航（窄屏为浮层抽屉）
 * @param navOpen 侧栏浮层当前是否展开；用于 aria-expanded / aria-label，读屏不能一直报「未展开」
 * @param aiOpen 右侧 AI 面板当前是否展开；决定按钮高亮与读屏文案
 * @param onToggleAi 切换 AI 面板开合（收起后面板整块卸载，不留竖条）
 */
export function Titlebar({
  onToggleNav,
  navOpen,
  aiOpen,
  onToggleAi,
}: {
  onToggleNav: () => void;
  navOpen: boolean;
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
    <header className="titlebar" data-tauri-drag-region>
      {/* 窄屏导航开关：宽屏下 CSS 隐藏 */}
      <button
        className="nav-toggle"
        id="navToggle"
        aria-label={navOpen ? "关闭导航" : "打开导航"}
        aria-expanded={navOpen}
        aria-controls="sidebar"
        onClick={onToggleNav}
      >
        <IconMenu className="i-18" />
      </button>

      {/* 品牌区：深蓝链环标记 + SmartLink 字标 */}
      <div className="brand" data-tauri-drag-region>
        <IconBrandMark />
        <div className="brand-text" data-tauri-drag-region>
          <div className="brand-line">
            <span className="brand-name" data-tauri-drag-region>
              <span data-tauri-drag-region>Smart</span>
              <span className="brand-accent" data-tauri-drag-region>
                Link
              </span>
            </span>
          </div>
        </div>
      </div>

      <div className="titlebar-actions">
        {/* 应用级功能键：与系统窗口三键以细竖线分区，避免混为一排 */}
        <div className="titlebar-tools">
          <button
            type="button"
            className={audioMuted ? "titlebar-tool-btn audio-toggle is-muted" : "titlebar-tool-btn audio-toggle"}
            aria-label={audioMuted ? "取消静音" : "静音远程声音"}
            aria-pressed={audioMuted}
            title={audioMuted ? "取消静音" : "静音远程声音"}
            onClick={toggleAudioMuted}
          >
            {audioMuted ? <IconVolumeMuted className="i-16" /> : <IconVolume className="i-16" />}
          </button>
          <button
            type="button"
            className={aiOpen ? "titlebar-ai-btn is-on" : "titlebar-ai-btn"}
            aria-label={aiOpen ? "收起智能助手" : "展开智能助手"}
            aria-pressed={aiOpen}
            title={aiOpen ? "收起智能助手（Ctrl+J）" : "展开智能助手（Ctrl+J）"}
            onClick={onToggleAi}
          >
            <IconAi className="i-14 titlebar-ai-icon" />
            <span className="titlebar-ai-label">AI</span>
          </button>
        </div>
        <span className="titlebar-divider" aria-hidden="true" />
        {/* Windows 三键：关闭键 hover 变红 */}
        <div className="win-controls">
          <button className="win-btn min" id="winMin" aria-label="最小化窗口" onClick={minimize}>
            <IconWinMin className="i-14" />
          </button>
          <button className="win-btn max" id="winMax" aria-label="最大化或还原窗口" onClick={toggleMaximize}>
            <IconWinMax className="i-12" />
          </button>
          <button className="win-btn close" id="winClose" aria-label="关闭窗口" onClick={close}>
            <IconWinClose className="i-14" />
          </button>
        </div>
      </div>
    </header>
  );
}
