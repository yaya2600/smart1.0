// 应用外壳：标题栏 + 侧边导航 + 路由主区 + 右侧 AI 面板 + 全局状态栏 + 详情抽屉。
// 逐段对照 pic/index.html 原型 div#app（原型 body 第 20-333 行）复刻四层结构：
//   .app(height:100vh 纵向 flex) = .titlebar(52px) + .shell(flex:1) + .statusbar(30px)
// 路由用 HashRouter：Tauri 生产环境以 file:// 加载，History 路由不可用。
// 注意：状态栏与抽屉都在 .app 内部、位于 .shell 之后（原型顺序）。
import { Suspense, lazy, useCallback, useEffect, useMemo, useState } from "react";
import { HashRouter, Navigate, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { Cast, Monitor, Radio } from "lucide-react";
import { Titlebar } from "./components/Titlebar";
import { SvgBrandDefs } from "./components/icons";
import { Sidebar } from "./components/Sidebar";
import { Overview } from "./pages/Overview";

// 非首屏主路由与默认收起的 AI 面板按需懒加载，缩短冷启动解析与执行时间。
const AiPanel = lazy(() => import("./components/AiPanel"));
const Listeners = lazy(() => import("./pages/Listeners").then((m) => ({ default: m.Listeners })));
const Payloads = lazy(() => import("./pages/Payloads").then((m) => ({ default: m.Payloads })));
const Logs = lazy(() => import("./pages/Logs").then((m) => ({ default: m.Logs })));
const Loot = lazy(() => import("./pages/Loot").then((m) => ({ default: m.Loot })));
const SettingsPage = lazy(() => import("./pages/settings"));
import { useServerStatus, type ServerStatus } from "./lib/useServerStatus";
import { APP_DISPLAY_VERSION, APP_SHORT_VERSION } from "./lib/version";
import { normalizeScreenUdpEndpoint } from "./lib/screenStreamCommand";
import { loadAiPanelState, saveAiPanelState } from "./lib/panel";
import { WORKBENCH_FOCUS_EVENT } from "./lib/toolJumpTarget";

/** localStorage 键名：记录侧栏收起状态（与原型一致）。 */
const SIDEBAR_KEY = "smartlink.sidebar";

/** 路由键 → HashRouter 路径 的映射（主导航 6 项；终端 / 文件 / 屏幕等 agent 深链不入表）。 */
const ROUTE_BY_KEY: Record<string, string> = {
  overview: "/",
  listener: "/listeners",
  payload: "/payloads",
  loot: "/loot",
  settings: "/settings",
  // 运行日志回归一级菜单；状态栏保留同名快捷入口。
  logs: "/logs",
};

/** HashRouter 路径 → 导航键 的反查表，用于侧栏高亮回填。 */
const KEY_BY_ROUTE: Record<string, string> = Object.fromEntries(
  Object.entries(ROUTE_BY_KEY).map(([key, path]) => [path, key]),
);

/**
 * 读取侧栏收起状态：localStorage 读取失败时按展开处理。
 * 与原型 try/catch 包裹的读取逻辑等价。
 */
function loadCollapsed(): boolean {
  try {
    return window.localStorage.getItem(SIDEBAR_KEY) === "collapsed";
  } catch {
    // 隐私模式或禁用存储时忽略持久化
    return false;
  }
}

/**
 * 全局状态栏：左侧为本机 Core 健康圆点 + 可点击的在线数 / 监听器快捷入口 + 屏幕 UDP 端口，
 * 右侧展示精简版本号（悬停可见完整构建时间戳）。高 26px，浅灰底色与主内容区拉开层次。
 */
function StatusBar({
  status,
  onNavigate,
}: {
  status: ServerStatus;
  onNavigate: (key: string) => void;
}) {
  const countsKnown = status.connected === true;
  const agentCountText = countsKnown ? String(status.agentsActive) : "—";
  const listenerCountText = countsKnown ? `${status.listenersRunning}/${status.listenersTotal}` : "—";

  let connectionText: string;
  let connectionTitle: string;
  let connectionStateClass: string;
  if (status.connected === true) {
    connectionText = "Core 已连接";
    connectionTitle = "本机 Core 健康检查正常，每 8 秒自动刷新";
    connectionStateClass = "statusbar-item is-online";
  } else if (status.connected === false) {
    connectionText = "Core 未连接";
    connectionTitle = status.error ? `本机 Core 健康检查失败：${status.error}` : "本机 Core 健康检查失败";
    connectionStateClass = "statusbar-item is-offline";
  } else {
    connectionText = "Core 探测中";
    connectionTitle = "本机 Core 尚未返回首次健康检查结果";
    connectionStateClass = "statusbar-item is-probing";
  }

  return (
    <footer className="statusbar">
      <div className="statusbar-left">
        <span className={connectionStateClass} title={connectionTitle}>
          <span className="statusbar-dot" aria-hidden="true" />
          {connectionText}
        </span>
        <span className="statusbar-sep" aria-hidden="true" />
        <button
          type="button"
          className="statusbar-btn"
          title="在线 agent 数（点击切到会话总览）"
          onClick={() => onNavigate("overview")}
        >
          <Monitor className="statusbar-icon size-3" aria-hidden="true" />
          在线 <span className="mono">{agentCountText}</span>
        </button>
        <span className="statusbar-sep" aria-hidden="true" />
        <button
          type="button"
          className="statusbar-btn"
          title="运行中的监听器数 / 总数（点击切到监听管理）"
          onClick={() => onNavigate("listener")}
        >
          <Radio className="statusbar-icon size-3" aria-hidden="true" />
          监听 <span className="mono">{listenerCountText}</span>
        </button>
        {status.screenUdpPort !== null ? (
          <>
            <span className="statusbar-sep" aria-hidden="true" />
            <span
              className="statusbar-item"
              title={
                status.screenUdpHost
                  ? `屏幕流 UDP 通道 ${status.screenUdpHost}:${status.screenUdpPort}`
                  : `屏幕流 UDP 通道端口 ${status.screenUdpPort}`
              }
            >
              <Cast className="statusbar-icon size-3" aria-hidden="true" />
              屏幕 <span className="mono">{status.screenUdpPort}</span>
            </span>
          </>
        ) : null}
      </div>
      <div className="status-right">
        <span className="statusbar-version" title={APP_DISPLAY_VERSION}>
          {APP_SHORT_VERSION}
        </span>
      </div>
    </footer>
  );
}

/**
 * 应用外壳主体：持有侧栏收起态、窄屏浮层态、详情抽屉态。
 * 侧栏收起态同步到 body 的 class 不适用（React 根节点就是 .app），
 * 因此改挂 .app.is-collapsed，CSS 侧已同步改写。
 */
function AppShell() {
  // 当前路由（用于侧栏高亮）
  const location = useLocation();
  // 路由跳转
  const navigate = useNavigate();

  // 侧栏收起状态：首次进入读 localStorage
  const [collapsed, setCollapsed] = useState(loadCollapsed);
  // AI 面板开合：收起时不占宽；首次真正展开前不挂载组件，冷启动不加载 vendor-markdown。
  const [aiOpen, setAiOpen] = useState(() => loadAiPanelState().open);
  const [aiEverOpened, setAiEverOpened] = useState(() => loadAiPanelState().open);
  // 窄屏（≤820px）侧栏浮层是否打开
  const [mobileOpen, setMobileOpen] = useState(false);
  // 核心服务实时状态：健康检查 + 监听器，8 秒一轮
  const status = useServerStatus();
  // 屏幕流 UDP 端点：从健康检查的 screen_udp_port / screen_udp_host 归一化。
  // 必须 useMemo：Screen 的启动 effect 以该对象为依赖，每次渲染新建对象会重复下发 2590。
  const screenUdpEndpoint = useMemo(
    () => normalizeScreenUdpEndpoint(status.screenUdpPort, status.screenUdpHost),
    [status.screenUdpPort, status.screenUdpHost],
  );

  // 收起态持久化（与原型 setItem 时机一致：切换时立即写）
  useEffect(() => {
    try {
      window.localStorage.setItem(SIDEBAR_KEY, collapsed ? "collapsed" : "expanded");
    } catch {
      // 存储不可用时静默降级，不影响界面
    }
  }, [collapsed]);

  // 切换 AI 面板开合：开合状态由外壳持有，收起时面板直接卸载。
  const toggleAi = useCallback(() => setAiOpen((prev) => !prev), []);

  // 开合状态落盘；首次展开后标记挂载，收起时顺带退出全屏，避免下次展开直接盖住工作区。
  useEffect(() => {
    if (aiOpen) setAiEverOpened(true);
    saveAiPanelState(aiOpen ? { open: true } : { open: false, fullscreen: false });
  }, [aiOpen]);

  // 全局快捷键：Ctrl+J 切换右侧 AI 面板，Ctrl+Shift+J 进入全屏态。
  // 输入框 / 文本域 / 可编辑区域里的同组合键原样放行，避免抢输入法或编辑器快捷键。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      // 只处理带 Ctrl（macOS 用 Cmd）的组合
      if (!event.ctrlKey && !event.metaKey) return;
      if (event.key.toLowerCase() !== "j") return;
      const target = event.target as HTMLElement | null;
      if (target) {
        const tag = target.tagName.toLowerCase();
        if (tag === "input" || tag === "textarea" || target.isContentEditable) return;
      }
      // 先判 Shift：Ctrl+Shift+J 是全屏，不能落进切换分支
      if (event.shiftKey) {
        if (aiOpen) {
          // 面板已挂载：交给面板自己切换，避免重复写盘后状态打架。
          window.dispatchEvent(new CustomEvent("smartlink:ai-panel:fullscreen"));
        } else {
          // 面板已收起：先写全屏标记再展开，面板首次挂载即读到全屏态。
          saveAiPanelState({ open: true, fullscreen: true });
          setAiOpen(true);
        }
      } else {
        toggleAi();
      }
      event.preventDefault();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [aiOpen, toggleAi]);

  // 其它入口（标题栏按钮以外）也可能发 toggle 事件，统一交给 toggleAi。
  useEffect(() => {
    const onToggle = () => toggleAi();
    window.addEventListener("smartlink:ai-panel:toggle", onToggle);
    return () => window.removeEventListener("smartlink:ai-panel:toggle", onToggle);
  }, [toggleAi]);

  // AiPanel 的齿轮按钮通过 window 事件请求打开设置页（detail.tab 指定页签）。
  // 设置页自己会监听同一事件切页签，但它只有在 /settings 挂载后才收得到；
  // 外壳只负责「不在设置页时导航过去」，已在设置页时直接放行，避免重新挂载打断页内状态。
  // 依赖路径：路由一变就要用新路径重新判断，否则闭包里的路径会一直停在首次渲染时。
  useEffect(() => {
    const onOpenSettings = () => {
      if (location.pathname === "/settings") return;
      navigate("/settings");
    };
    window.addEventListener("smartlink:settings:open", onOpenSettings);
    return () => window.removeEventListener("smartlink:settings:open", onOpenSettings);
  }, [location.pathname, navigate]);

  // ToolTrail 点「切到会话」时，若当前不在首页则先导航回 `/`，由 Overview 消费暂存跳转（WP-2.2）。
  useEffect(() => {
    const onWorkbenchFocus = () => {
      if (location.pathname === "/") return;
      navigate("/");
    };
    window.addEventListener(WORKBENCH_FOCUS_EVENT, onWorkbenchFocus);
    return () => window.removeEventListener(WORKBENCH_FOCUS_EVENT, onWorkbenchFocus);
  }, [location.pathname, navigate]);

  // 窄屏浮层打开时按 Esc 关闭：键盘用户可以退出抽屉，不必非要点遮罩
  useEffect(() => {
    if (!mobileOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMobileOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [mobileOpen]);

  // 侧栏导航点击：跳转对应路由
  const handleNavigate = useCallback(
    (key: string) => {
      const path = ROUTE_BY_KEY[key];
      if (path) navigate(path);
    },
    [navigate],
  );

  // 当前高亮导航键：路由反查；未命中（终端 / 文件 / 屏幕）则不高亮任何项
  const activeKey = KEY_BY_ROUTE[location.pathname] ?? "";

  return (
    <div className={collapsed ? "app is-collapsed" : "app"} id="app">
      {/* 内联 SVG 素材定义：品牌标记 symbol 必须挂载后才能被 <use> 引用 */}
      <SvgBrandDefs />
      <Titlebar
        onToggleNav={() => setMobileOpen((prev) => !prev)}
        navOpen={mobileOpen}
        aiOpen={aiOpen}
        onToggleAi={toggleAi}
      />
      <div className="shell">
        <Sidebar
          activeKey={activeKey}
          onNavigate={handleNavigate}
          collapsed={collapsed}
          onToggleCollapse={() => setCollapsed((prev) => !prev)}
          mobileOpen={mobileOpen}
          onCloseMobile={() => setMobileOpen(false)}
        />
        <main className="main">
          <div className="content">
            <Suspense fallback={null}>
              <Routes>
                <Route path="/" element={<Overview screenUdpEndpoint={screenUdpEndpoint} />} />
                {/* 监听管理：真实列表 */}
                <Route path="/listeners" element={<Listeners />} />
                <Route path="/payloads" element={<Payloads />} />
                {/* 运行日志：一级菜单页；状态栏快捷入口也指向这里 */}
                <Route path="/logs" element={<Logs />} />
                {/* 抓取结果：浏览 agent 上传的文件 / 凭据，支持预览与另存 */}
                <Route path="/loot" element={<Loot />} />
                {/* 系统设置：模型服务 / 技能工具 / MCP / 界面 / 关于诊断五个页签 */}
                <Route path="/settings" element={<SettingsPage />} />
                {/* 未知或旧深链统一落回会话总览 */}
                <Route path="*" element={<Navigate to="/" replace />} />
              </Routes>
            </Suspense>
          </div>
        </main>
        {/* 右侧 AI 面板：与路由 outlet 平级；首次展开前按需懒加载，展开过则隐藏保状态 */}
        {aiEverOpened ? (
          <Suspense fallback={null}>
            <AiPanel
              open={aiOpen}
              onCollapse={() => {
                setAiOpen(false);
                saveAiPanelState({ open: false, fullscreen: false });
              }}
            />
          </Suspense>
        ) : null}
      </div>
      <StatusBar status={status} onNavigate={handleNavigate} />
      {/* 窄屏侧栏浮层的遮罩，仅在 820px 以下由 CSS 显示 */}
      {mobileOpen ? (
        <div className="nav-scrim" aria-hidden="true" onClick={() => setMobileOpen(false)} />
      ) : null}
    </div>
  );
}

/** 应用入口：ToastProvider 包住整个外壳，任意层级都能触发提示。 */
export default function App() {
  // ToastProvider 由 main.tsx 在最外层注入，此处不再重复包裹
  return (
    <HashRouter>
      <AppShell />
    </HashRouter>
  );
}
