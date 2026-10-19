// 应用外壳：标题栏 + 侧边导航 + 路由主区 + 全局状态栏 + 详情抽屉。
// 逐段对照 pic/index.html 原型 div#app（原型 body 第 20-333 行）复刻四层结构：
//   .app(height:100vh 纵向 flex) = .titlebar(52px) + .shell(flex:1) + .statusbar(30px)
// 路由用 HashRouter：Tauri 生产环境以 file:// 加载，History 路由不可用。
// 注意：状态栏与抽屉都在 .app 内部、位于 .shell 之后（原型顺序）。
import { useCallback, useEffect, useState } from "react";
import { HashRouter, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { Titlebar } from "./components/Titlebar";
import { IconShield, SvgBrandDefs } from "./components/icons";
import { Sidebar } from "./components/Sidebar";
import { Overview } from "./pages/Overview";
import { Terminal } from "./pages/Terminal";
import { Placeholder } from "./pages/Placeholder";
import { SessionDrawer } from "./components/SessionDrawer";
import type { SessionRecord } from "./data/mockSessions";

/** localStorage 键名：记录侧栏收起状态（与原型一致）。 */
const SIDEBAR_KEY = "smartc2.sidebar";

/** 状态栏左侧连接信息：M1 演示写死值。 */
const STATUS_CONN = {
  /** 操作员@服务器:端口 */
  who: "operator@192.168.50.48:40056",
} as const;

/** 状态栏右侧指标：M1 演示写死值。 */
const STATUS_METRICS = {
  /** 往返延迟 */
  latency: "18 ms",
  /** teamserver 进程 CPU 占用 */
  cpu: "4%",
  /** teamserver 进程内存占用 */
  mem: "128 MB",
  /** 版本号 */
  version: "Smart C2 V1.0.0",
} as const;

/** 侧边导航路由键 → HashRouter 路径 的映射（原型 8 个主导航 + 2 个底部项）。 */
const ROUTE_BY_KEY: Record<string, string> = {
  overview: "/",
  listener: "/listeners",
  payload: "/payloads",
  credential: "/credentials",
  graph: "/graph",
  operator: "/operators",
  audit: "/audit",
  scripts: "/scripts",
  settings: "/settings",
  about: "/about",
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
 * 全局状态栏：左侧连接身份，右侧实时指标。
 * 位于 .app 最外层底部，高度 30px（原型 CSS .statusbar）。
 */
function StatusBar() {
  return (
    <footer className="statusbar">
      <div className="status-left">
        <span className="status-online">
          <span className="dot" aria-hidden="true" />
          <span className="status-conn">已连接</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span className="mono">{STATUS_CONN.who}</span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          <IconShield className="i-12" />
          TLS 指纹已固定
        </span>
      </div>
      <div className="status-right">
        <span>延迟 <span className="mono status-good">{STATUS_METRICS.latency}</span></span>
        <span className="status-sep" aria-hidden="true" />
        <span>CPU <span className="mono status-good">{STATUS_METRICS.cpu}</span></span>
        <span className="status-sep" aria-hidden="true" />
        <span>MEM <span className="mono status-info">{STATUS_METRICS.mem}</span></span>
        <span className="status-sep" aria-hidden="true" />
        <span className="mono">{STATUS_METRICS.version}</span>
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
  // 窄屏（≤820px）侧栏浮层是否打开
  const [mobileOpen, setMobileOpen] = useState(false);
  // 详情抽屉中的会话；null 表示抽屉关闭
  const [drawerRow, setDrawerRow] = useState<SessionRecord | null>(null);
  // 交互终端的目标 agent id：从抽屉「打开控制台」带入；空串表示未指定
  const [terminalAgentId, setTerminalAgentId] = useState<string>("");

  // 收起态持久化（与原型 setItem 时机一致：切换时立即写）
  useEffect(() => {
    try {
      window.localStorage.setItem(SIDEBAR_KEY, collapsed ? "collapsed" : "expanded");
    } catch {
      // 存储不可用时静默降级，不影响界面
    }
  }, [collapsed]);

  // 关闭详情抽屉
  const closeDrawer = useCallback(() => setDrawerRow(null), []);

  // 从会话抽屉进入交互终端：带上 agent id 并跳转
  const openTerminal = useCallback(
    (row: SessionRecord) => {
      setTerminalAgentId(row.id);
      navigate("/terminal");
    },
    [navigate],
  );

  // 侧栏导航点击：跳转对应路由
  const handleNavigate = useCallback(
    (key: string) => {
      const path = ROUTE_BY_KEY[key];
      if (path) navigate(path);
    },
    [navigate],
  );

  // 当前高亮导航键：路由反查，未命中回落 overview
  const activeKey = KEY_BY_ROUTE[location.pathname] ?? "overview";

  return (
    <div className={collapsed ? "app is-collapsed" : "app"} id="app">
      {/* 内联 SVG 素材定义：品牌标记 symbol 必须挂载后才能被 <use> 引用 */}
      <SvgBrandDefs />
      <Titlebar onToggleNav={() => setMobileOpen((prev) => !prev)} />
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
            <Routes>
              <Route path="/" element={<Overview onOpenDrawer={setDrawerRow} />} />
              {/* 交互终端：从会话抽屉进入，侧栏无对应项（原型导航固定 8 项） */}
              <Route
                path="/terminal"
                element={<Terminal initialAgentId={terminalAgentId} />}
              />
              {/* v0.3 未实现模块统一占位，路由与侧边导航一一对应 */}
              <Route path="/listeners" element={<Placeholder />} />
              <Route path="/payloads" element={<Placeholder />} />
              <Route path="/credentials" element={<Placeholder />} />
              <Route path="/graph" element={<Placeholder />} />
              <Route path="/operators" element={<Placeholder />} />
              <Route path="/audit" element={<Placeholder />} />
              <Route path="/scripts" element={<Placeholder />} />
              <Route path="/settings" element={<Placeholder />} />
              <Route path="/about" element={<Placeholder />} />
            </Routes>
          </div>
        </main>
      </div>
      <StatusBar />
      {/* 详情抽屉挂在 .app 内、状态栏之后 */}
      <SessionDrawer row={drawerRow} onClose={closeDrawer} onOpenTerminal={openTerminal} />
      {/* 窄屏侧栏浮层的遮罩，仅在 820px 以下由 CSS 显示 */}
      {mobileOpen ? (
        <div className="nav-scrim" style={{ display: "block" }} onClick={() => setMobileOpen(false)} />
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
