// 应用外壳：标题栏 + 侧边导航 + 路由主区 + 全局状态栏 + 详情抽屉。
// 逐段对照 pic/index.html 原型 div#app（原型 body 第 20-333 行）复刻四层结构：
//   .app(height:100vh 纵向 flex) = .titlebar(52px) + .shell(flex:1) + .statusbar(30px)
// 路由用 HashRouter：Tauri 生产环境以 file:// 加载，History 路由不可用。
// 注意：状态栏与抽屉都在 .app 内部、位于 .shell 之后（原型顺序）。
import { useCallback, useEffect, useMemo, useState } from "react";
import { HashRouter, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { Titlebar } from "./components/Titlebar";
import { SvgBrandDefs } from "./components/icons";
import { Sidebar } from "./components/Sidebar";
import { Overview } from "./pages/Overview";
import { Terminal } from "./pages/Terminal";
import { Files } from "./pages/Files";
import { Screen } from "./pages/Screen";
import { Listeners } from "./pages/Listeners";
import { Payloads } from "./pages/Payloads";
import { AiChat } from "./pages/AiChat";
import { Knowledge } from "./pages/Knowledge";
import { Scripts } from "./pages/Scripts";
import { Logs } from "./pages/Logs";
import { Events } from "./pages/Events";
import { Loot } from "./pages/Loot";
import { Jobs } from "./pages/Jobs";
import { SystemInfo } from "./pages/SystemInfo";
import { Settings } from "./pages/Settings";
import { SessionDrawer } from "./components/SessionDrawer";
import type { SessionRecord } from "./lib/sessionTypes";
import { useServerStatus } from "./lib/useServerStatus";
import { useNavCounts } from "./lib/useNavCounts";
import { APP_DISPLAY_VERSION } from "./lib/version";
import type { ServerStatus } from "./lib/useServerStatus";
import { normalizeScreenUdpEndpoint } from "./lib/screenStreamCommand";

/** localStorage 键名：记录侧栏收起状态（与原型一致）。 */
const SIDEBAR_KEY = "smartc2.sidebar";

/** 侧边导航路由键 → HashRouter 路径 的映射（12 个主导航）。 */
const ROUTE_BY_KEY: Record<string, string> = {
  overview: "/",
  listener: "/listeners",
  payload: "/payloads",
  aiChat: "/ai-chat",
  knowledge: "/knowledge",
  scripts: "/scripts",
  logs: "/logs",
  events: "/events",
  loot: "/loot",
  jobs: "/jobs",
  settings: "/settings",
  system: "/system",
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
 * 全局状态栏：左侧「连接状态 + 实测延迟」，右侧版本号。
 * v2 为单进程单二进制，不再展示 teamserver 地址：健康检查直接打到进程内的 Core。
 * 位于 .app 最外层底部，高度 30px（原型 CSS .statusbar）。
 */
function StatusBar({ status }: { status: ServerStatus }) {
  // 健康检查是否成功；null 表示首轮探测尚未返回
  const online = status.connected === true;
  const pending = status.connected === null;
  // 连接状态文案：探测中不谎报「已连接」
  const connectionText = pending ? "连接中…" : online ? "已连接" : "未连接";
  // 延迟只在健康检查成功时才有意义，失败时显示占位符
  const latencyText = status.latencyMs === null ? "--" : `${status.latencyMs} ms`;
  // 状态灯样式：探测中为黄色，成功为绿色，失败为红色
  const onlineClass = pending
    ? "status-online is-pending"
    : online
      ? "status-online"
      : "status-online is-offline";

  return (
    <footer className="statusbar">
      <div className="status-left">
        <span className={onlineClass}>
          <span className="dot" aria-hidden="true" />
          <span className="status-conn">{connectionText}</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          延迟 <span className="mono status-good">{latencyText}</span>
        </span>
      </div>
      <div className="status-right">
        <span className="mono">{APP_DISPLAY_VERSION}</span>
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
  // 文件传输页的目标 agent id：从抽屉「文件传输」带入；空串表示未指定
  const [filesAgentId, setFilesAgentId] = useState<string>("");
  // 屏幕监控页的目标 agent id：从抽屉「屏幕监控」带入；空串表示未指定
  const [screenAgentId, setScreenAgentId] = useState<string>("");
  // teamserver 实时状态：健康检查 + 监听器 + 操作员，8 秒一轮
  const status = useServerStatus();
  // 屏幕流 UDP 端点：从健康检查的 screen_udp_port / screen_udp_host 归一化。
  // 必须 useMemo：Screen 的启动 effect 以该对象为依赖，每次渲染新建对象会重复下发 2590。
  const screenUdpEndpoint = useMemo(
    () => normalizeScreenUdpEndpoint(status.screenUdpPort, status.screenUdpHost),
    [status.screenUdpPort, status.screenUdpHost],
  );
  // 侧栏徽章：载荷与 AI 待审批来自进程内命令，脚本来自本机
  const navCounts = useNavCounts(status);

  // 收起态持久化（与原型 setItem 时机一致：切换时立即写）
  useEffect(() => {
    try {
      window.localStorage.setItem(SIDEBAR_KEY, collapsed ? "collapsed" : "expanded");
    } catch {
      // 存储不可用时静默降级，不影响界面
    }
  }, [collapsed]);

  // 窄屏浮层打开时按 Esc 关闭：键盘用户可以退出抽屉，不必非要点遮罩
  useEffect(() => {
    if (!mobileOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMobileOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [mobileOpen]);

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

  // 从会话抽屉进入文件传输：带上 agent id 并跳转
  const openFiles = useCallback(
    (row: SessionRecord) => {
      setFilesAgentId(row.id);
      navigate("/files");
    },
    [navigate],
  );

  // 从会话抽屉进入屏幕监控：带上 agent id 并跳转
  const openScreen = useCallback(
    (row: SessionRecord) => {
      setScreenAgentId(row.id);
      navigate("/screen");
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
      <Titlebar onToggleNav={() => setMobileOpen((prev) => !prev)} navOpen={mobileOpen} />
      <div className="shell">
        <Sidebar
          activeKey={activeKey}
          onNavigate={handleNavigate}
          collapsed={collapsed}
          onToggleCollapse={() => setCollapsed((prev) => !prev)}
          mobileOpen={mobileOpen}
          onCloseMobile={() => setMobileOpen(false)}
          status={status}
          navCounts={navCounts}
        />
        <main className="main">
          <div className="content">
            <Routes>
              <Route path="/" element={<Overview onOpenDrawer={setDrawerRow} />} />
              {/* 交互终端：从会话抽屉进入，侧栏无对应项（原型导航固定 9 项） */}
              <Route path="/terminal" element={<Terminal initialAgentId={terminalAgentId} />} />
              {/* 文件传输：本地 / 远端双栏 + 传输历史，从会话抽屉进入 */}
              <Route path="/files" element={<Files initialAgentId={filesAgentId} />} />
              {/* 屏幕监控：订阅 agent 的 H.264 实时桌面，从会话抽屉进入 */}
              <Route
                path="/screen"
                element={<Screen initialAgentId={screenAgentId} screenUdpEndpoint={screenUdpEndpoint} />}
              />
              {/* 监听管理：真实列表 */}
              <Route path="/listeners" element={<Listeners />} />
              <Route path="/payloads" element={<Payloads />} />
              {/* AI 对话：自然语言驱动 teamserver 自带 AI，危险动作在此确认 */}
              <Route path="/ai-chat" element={<AiChat />} />
              {/* 知识库：会话蒸馏候选经人工确认后入库的长期经验 */}
              <Route path="/knowledge" element={<Knowledge />} />
              <Route path="/scripts" element={<Scripts />} />
              {/* 运行日志：读取 exe 同级 logs/ 下的 tracing 日志 */}
              <Route path="/logs" element={<Logs />} />
              {/* 事件流：订阅 agent:event 实时展示监听器 / 会话 / 服务端事件 */}
              <Route path="/events" element={<Events />} />
              {/* 抓取结果：浏览 agent 上传的截图 / 文件 / 凭据，支持预览与另存 */}
              <Route path="/loot" element={<Loot />} />
              <Route path="/jobs" element={<Jobs />} />
              {/* AI 设置：界面里直接配置供应商与 API 密钥（明文存本机 SQLite） */}
              <Route path="/settings" element={<Settings />} />
              {/* 系统信息：版本、profile / 数据库 / 日志路径与数据库占用 */}
              <Route path="/system" element={<SystemInfo />} />
            </Routes>
          </div>
        </main>
      </div>
      <StatusBar status={status} />
      {/* 详情抽屉挂在 .app 内、状态栏之后 */}
      <SessionDrawer
        row={drawerRow}
        onClose={closeDrawer}
        onOpenTerminal={openTerminal}
        onOpenFiles={openFiles}
        onOpenScreen={openScreen}
      />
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
