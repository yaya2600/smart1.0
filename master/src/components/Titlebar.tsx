// 自绘标题栏：窄屏汉堡 + 品牌区 + 连接状态 + 加密徽标 + Windows 窗口三键。
// 逐段对照 pic/index.html 原型 header.titlebar（原型 body 第 21-46 行）复刻：
//   顺序 nav-toggle → brand → titlebar-actions(crypto + win-controls)。
// 窗口控制走 Tauri window API；整条标题栏加 data-tauri-drag-region 可拖拽移动窗口。
import type { Window as TauriWindow } from "@tauri-apps/api/window";
import { IconBrandMark, IconLockSmall, IconMenu, IconWinClose, IconWinMax, IconWinMin } from "./icons";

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

/** teamserver 连接信息：M1 为演示写死值，M2 由 REST/WebSocket 实际状态替换。 */
const CONN = {
  /** 连接状态文案，原型固定「已连接」 */
  label: "已连接",
  /** 团队服务器地址，与侧栏 server-card 保持一致 */
  host: "192.168.50.48",
} as const;

/** 加密通道徽标：固定展示协商好的套件名。 */
const CRYPTO_SUITE = "AES-256-CTR";

/**
 * 窄屏汉堡按钮：仅在 820px 以下断点由 CSS 显示（.nav-toggle 默认 display:none）。
 * @param onToggle 打开/收起侧边导航（窄屏为浮层抽屉）
 */
export function Titlebar({ onToggleNav }: { onToggleNav: () => void }) {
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
        aria-label="打开导航"
        aria-expanded={false}
        aria-controls="sidebar"
        onClick={onToggleNav}
      >
        <IconMenu className="i-18" />
      </button>

      {/* 品牌区：白底蓝连接标记 + Smart C2 字标 */}
      <div className="brand" data-tauri-drag-region>
        <IconBrandMark />
        <div className="brand-text" data-tauri-drag-region>
          <div className="brand-line">
            <span className="brand-name" data-tauri-drag-region>
              <span data-tauri-drag-region>Smart</span>
              <span className="brand-c2" data-tauri-drag-region>C2</span>
            </span>
          </div>
        </div>
      </div>

      <div className="titlebar-actions">
        {/* 连接状态胶囊：绿点 + 已连接 + 服务器地址 */}
        <div className="conn-chip">
          <span className="dot" aria-hidden="true" />
          <span className="conn-label">{CONN.label}</span>
          <span className="conn-sep" aria-hidden="true" />
          <span className="conn-host mono">{CONN.host}</span>
        </div>

        {/* 加密通道徽标：980px 以下由 CSS 隐藏 */}
        <span className="crypto">
          <IconLockSmall className="i-12" />
          {CRYPTO_SUITE}
        </span>

        {/* Windows 三键：关闭键 hover 必需变红（原型 .win-btn.close:hover） */}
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
