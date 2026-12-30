// 应用外壳：标题栏 + 侧边导航 + 路由主区 + 右侧 AI 面板 + 全局状态栏 + 详情抽屉。
// 逐段对照 pic/index.html 原型 div#app（原型 body 第 20-333 行）复刻四层结构：
//   .app(height:100vh 纵向 flex) = .titlebar(52px) + .shell(flex:1) + .statusbar(30px)
// 路由用 HashRouter：Tauri 生产环境以 file:// 加载，History 路由不可用。
// 注意：状态栏与抽屉都在 .app 内部、位于 .shell 之后（原型顺序）。
import { Suspense, lazy, useCallback, useEffect, useMemo, useState } from "react";
import { HashRouter, Navigate, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { Cast, Monitor, Radio } from "lucide-react";
import { Titlebar } from "./components/Titlebar";
import { IconViewCard, IconViewList, SvgBrandDefs } from "./components/icons";
import { Overview } from "./pages/Overview";

// 非首屏主路由与默认收起的 AI 面板按需懒加载，缩短冷启动解析与执行时间。
const AiPanel = lazy(() => import("./components/AiPanel"));
const Logs = lazy(() => import("./pages/Logs").then((m) => ({ default: m.Logs })));
const SettingsPage = lazy(() => import("./pages/settings"));
import { useServerStatus, type ServerStatus } from "./lib/useServerStatus";
import { normalizeScreenUdpEndpoint } from "./lib/screenStreamCommand";
import { loadAiPanelState, saveAiPanelState } from "./lib/panel";
import { WORKBENCH_FOCUS_EVENT } from "./lib/toolJumpTarget";
import { loadOverviewView, saveOverviewView, type OverviewView } from "./lib/overviewView";

/** 路由键 → HashRouter 路径 的映射（标题栏主导航 3 项；终端 / 文件 / 屏幕等 agent 深链不入表）。 */
const ROUTE_BY_KEY: Record<string, string> = {
  overview: "/",
  logs: "/logs",
  settings: "/settings",
};

/** HashRouter 路径 → 导航键 的反查表，用于侧栏高亮回填。 */
const KEY_BY_ROUTE: Record<string, string> = Object.fromEntries(
  Object.entries(ROUTE_BY_KEY).map(([key, path]) => [path, key]),
);

/**
 * 全局状态栏：左侧为本机 Core 健康圆点 + 可点击的在线数 / 监听器快捷入口 + 屏幕 UDP 端口，
 * 右侧展示精简版本号（悬停可见完整构建时间戳）。高 32px，浅灰底色与主内容区拉开层次。
 */
function StatusBar({
  status,
  onNavigate,
  showViewSwitch,
  overviewView,
  onOverviewViewChange,
}: {
  status: ServerStatus;
  onNavigate: (key: string) => void;
  /** 是否显示会话总览的视图切换按钮（仅会话总览页） */
  showViewSwitch: boolean;
  /** 当前会话总览视图 */
  overviewView: OverviewView;
  /** 切换会话总览视图 */
  onOverviewViewChange: (view: OverviewView) => void;
}) {
  const countsKnown = status.connected === true;
  const agentCountText = countsKnown ? String(status.agentsActive) : "—";
  const listenerCountText = countsKnown ? `${status.listenersRunning}/${status.listenersTotal}` : "—";

  let connectionText: string;
  let connectionTitle: string;
  let connectionToneClass: string;
  let dotClass: string;
  if (status.connected === true) {
    connectionText = "Core 已连接";
    connectionTitle = "本机 Core 健康检查正常，每 8 秒自动刷新";
    connectionToneClass = "text-text font-medium";
    dotClass = "bg-success shadow-[0_0_0_2px_var(--green-soft)]";
  } else if (status.connected === false) {
    connectionText = "Core 未连接";
    connectionTitle = status.error ? `本机 Core 健康检查失败：${status.error}` : "本机 Core 健康检查失败";
    connectionToneClass = "text-danger font-medium";
    dotClass = "bg-danger shadow-[0_0_0_2px_var(--red-soft)]";
  } else {
    connectionText = "Core 探测中";
    connectionTitle = "本机 Core 尚未返回首次健康检查结果";
    connectionToneClass = "";
    dotClass = "bg-warning shadow-[0_0_0_2px_var(--amber-soft)]";
  }

  const statusBtn =
    "group inline-flex items-center gap-1 h-[22px] px-1.5 border-0 rounded-sm bg-transparent text-inherit whitespace-nowrap flex-none transition-colors hover:bg-surface-3 hover:text-text";
  const statusIcon = "text-text-3 flex-none group-hover:text-primary";

  return (
    <footer className="z-20 flex-none h-[var(--statusbar-h)] flex items-center justify-between gap-3 px-2.5 bg-background text-[11.5px] text-text-2 tabular-nums">
      <div className="flex items-center gap-1 min-w-0 overflow-hidden whitespace-nowrap">
        <span
          className={`inline-flex items-center gap-[5px] h-[22px] px-1.5 rounded-sm flex-none ${connectionToneClass}`}
          title={connectionTitle}
        >
          <span className={`size-1.5 rounded-full flex-none ${dotClass}`} aria-hidden="true" />
          {connectionText}
        </span>
        <span className="w-px h-3 bg-line-strong flex-none mx-0.5" aria-hidden="true" />
        <button
          type="button"
          className={statusBtn}
          title="在线 agent 数（点击切到会话总览）"
          onClick={() => onNavigate("overview")}
        >
          <Monitor className={`statusbar-icon size-3 ${statusIcon}`} aria-hidden="true" />
          在线 <span className="mono text-text font-medium">{agentCountText}</span>
        </button>
        <span className="w-px h-3 bg-line-strong flex-none mx-0.5" aria-hidden="true" />
        <button
          type="button"
          className={statusBtn}
          title="运行中的监听器数 / 总数（点击切到系统设置 · 监听管理）"
          onClick={() => onNavigate("listener")}
        >
          <Radio className={`statusbar-icon size-3 ${statusIcon}`} aria-hidden="true" />
          监听 <span className="mono text-text font-medium">{listenerCountText}</span>
        </button>
        {status.screenUdpPort !== null ? (
          <>
            <span className="w-px h-3 bg-line-strong flex-none mx-0.5" aria-hidden="true" />
            <span
              className="inline-flex items-center gap-[5px] h-[22px] px-1.5 rounded-sm flex-none text-text-2"
              title={
                status.screenUdpHost
                  ? `屏幕流 UDP 通道 ${status.screenUdpHost}:${status.screenUdpPort}`
                  : `屏幕流 UDP 通道端口 ${status.screenUdpPort}`
              }
            >
              <Cast className={`statusbar-icon size-3 ${statusIcon}`} aria-hidden="true" />
              屏幕 <span className="mono text-text font-medium">{status.screenUdpPort}</span>
            </span>
          </>
        ) : null}
      </div>
      <div className="flex items-center gap-2 min-w-0 whitespace-nowrap">
        {showViewSwitch ? (
          <div
            className="inline-flex items-center gap-0.5 p-0.5 rounded-[6px] bg-surface-3/80 border border-line"
            role="group"
            aria-label="会话总览视图"
          >
            <button
              type="button"
              className={`w-[26px] h-[20px] inline-flex items-center justify-center rounded-[4px] border border-transparent transition-colors ${
                overviewView === "list"
                  ? "bg-surface border-line text-primary shadow-[var(--shadow-1)]"
                  : "text-text-3 hover:text-text"
              }`}
              aria-label="列表视图"
              aria-pressed={overviewView === "list"}
              title="列表视图"
              onClick={() => onOverviewViewChange("list")}
            >
              <IconViewList className="size-3.5" />
            </button>
            <button
              type="button"
              className={`w-[26px] h-[20px] inline-flex items-center justify-center rounded-[4px] border border-transparent transition-colors ${
                overviewView === "cards"
                  ? "bg-surface border-line text-primary shadow-[var(--shadow-1)]"
                  : "text-text-3 hover:text-text"
              }`}
              aria-label="卡片视图"
              aria-pressed={overviewView === "cards"}
              title="卡片视图"
              onClick={() => onOverviewViewChange("cards")}
            >
              <IconViewCard className="size-3.5" />
            </button>
          </div>
        ) : null}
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
  // 当前路由（用于标题栏高亮）
  const location = useLocation();
  // 路由跳转
  const navigate = useNavigate();

  // 会话总览视图偏好：列表（默认）/ 主机卡片，切换后落盘以便重启保留。
  const [overviewView, setOverviewView] = useState<OverviewView>(loadOverviewView);
  // AI 面板开合：收起时不占宽；首次真正展开前不挂载组件，冷启动不加载 vendor-markdown。
  const [aiOpen, setAiOpen] = useState(() => loadAiPanelState().open);
  const [aiEverOpened, setAiEverOpened] = useState(() => loadAiPanelState().open);
  // 核心服务实时状态：健康检查 + 监听器，8 秒一轮
  const status = useServerStatus();
  // 屏幕流 UDP 端点：从健康检查的 screen_udp_port / screen_udp_host 归一化。
  // 必须 useMemo：Screen 的启动 effect 以该对象为依赖，每次渲染新建对象会重复下发 2590。
  const screenUdpEndpoint = useMemo(
    () => normalizeScreenUdpEndpoint(status.screenUdpPort, status.screenUdpHost),
    [status.screenUdpPort, status.screenUdpHost],
  );

  // 视图偏好落盘：localStorage 写失败不影响本次切换。
  useEffect(() => {
    saveOverviewView(overviewView);
  }, [overviewView]);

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
    const onOpenSettings = (event: Event) => {
      const detail = (event as CustomEvent<{ tab?: unknown }>).detail;
      const tab = typeof detail?.tab === "string" && detail.tab.trim() ? detail.tab.trim() : null;
      const target = tab ? `/settings?tab=${encodeURIComponent(tab)}` : "/settings";
      if (location.pathname === "/settings" && (!tab || location.search === `?tab=${encodeURIComponent(tab)}`)) {
        return;
      }
      navigate(target);
    };
    window.addEventListener("smartlink:settings:open", onOpenSettings);
    return () => window.removeEventListener("smartlink:settings:open", onOpenSettings);
  }, [location.pathname, location.search, navigate]);

  // ToolTrail 点「切到会话」时，若当前不在首页则先导航回 `/`，由 Overview 消费暂存跳转（WP-2.2）。
  useEffect(() => {
    const onWorkbenchFocus = () => {
      if (location.pathname === "/") return;
      navigate("/");
    };
    window.addEventListener(WORKBENCH_FOCUS_EVENT, onWorkbenchFocus);
    return () => window.removeEventListener(WORKBENCH_FOCUS_EVENT, onWorkbenchFocus);
  }, [location.pathname, navigate]);

  // 标题栏 / 状态栏导航点击：跳转对应路由；旧监听/载荷入口落到设置对应页签
  const handleNavigate = useCallback(
    (key: string) => {
      if (key === "listener") {
        navigate("/settings?tab=listeners");
        return;
      }
      if (key === "payload") {
        navigate("/settings?tab=payloads");
        return;
      }
      const path = ROUTE_BY_KEY[key];
      if (path) navigate(path);
    },
    [navigate],
  );

  // 当前高亮导航键：路由反查；未命中（终端 / 文件 / 屏幕）则不高亮任何项
  const activeKey = KEY_BY_ROUTE[location.pathname] ?? "";

  return (
    <div className="h-screen min-w-[320px] flex flex-col bg-background [background:var(--app-bg)]" id="app">
      {/* 内联 SVG 素材定义：品牌标记 symbol 必须挂载后才能被 <use> 引用 */}
      <SvgBrandDefs />
      <Titlebar activeKey={activeKey} onNavigate={handleNavigate} aiOpen={aiOpen} onToggleAi={toggleAi} />
      <div className="flex-1 min-h-0 flex">
        <main className="flex-1 min-w-0 flex flex-col">
          <div className="flex-1 min-h-0 px-1 py-0.5 flex flex-col gap-0.5 max-[760px]:overflow-y-auto [@media(max-height:740px)]:overflow-y-auto">
            <Suspense fallback={null}>
              <Routes>
                <Route path="/" element={<Overview screenUdpEndpoint={screenUdpEndpoint} view={overviewView} />} />
                {/* 系统日志：运行日志 / 事件流 / 抓取结果三视图 */}
                <Route path="/logs" element={<Logs />} />
                {/* 系统设置：监听管理 / 载荷生成 / 模型服务 / 技能工具 / MCP / 界面 / 关于诊断 */}
                <Route path="/settings" element={<SettingsPage />} />
                {/* 旧一级入口深链重定向到新归属页 */}
                <Route path="/listeners" element={<Navigate to="/settings?tab=listeners" replace />} />
                <Route path="/payloads" element={<Navigate to="/settings?tab=payloads" replace />} />
                <Route path="/loot" element={<Navigate to="/logs?view=loot" replace />} />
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
      <StatusBar
        status={status}
        onNavigate={handleNavigate}
        showViewSwitch={location.pathname === "/"}
        overviewView={overviewView}
        onOverviewViewChange={setOverviewView}
      />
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
