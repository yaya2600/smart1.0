// 应用外壳：标题栏 + 侧边导航 + 路由主区 + 右侧 AI 面板 + 全局状态栏 + 详情抽屉。
// 逐段对照 pic/index.html 原型 div#app（原型 body 第 20-333 行）复刻四层结构：
//   .app(height:100vh 纵向 flex) = .titlebar(52px) + .shell(flex:1) + .statusbar(30px)
// 路由用 HashRouter：Tauri 生产环境以 file:// 加载，History 路由不可用。
// 注意：状态栏与抽屉都在 .app 内部、位于 .shell 之后（原型顺序）。
import { useCallback, useEffect, useMemo, useState } from "react";
import { HashRouter, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { Titlebar } from "./components/Titlebar";
import { SvgBrandDefs } from "./components/icons";
import { Sidebar } from "./components/Sidebar";
import AiPanel from "./components/AiPanel";
import { Overview } from "./pages/Overview";
import { Terminal } from "./pages/Terminal";
import { Files } from "./pages/Files";
import { Screen } from "./pages/Screen";
import { Listeners } from "./pages/Listeners";
import { Payloads } from "./pages/Payloads";
import { Scripts } from "./pages/Scripts";
import { Logs } from "./pages/Logs";
import { Loot } from "./pages/Loot";
import RemotePage from "./pages/remote";
import SettingsPage from "./pages/settings";
import { SessionDrawer } from "./components/SessionDrawer";
import type { SessionRecord } from "./lib/sessionTypes";
import { useServerStatus, type ServerStatus } from "./lib/useServerStatus";
import { APP_DISPLAY_VERSION } from "./lib/version";
import { normalizeScreenUdpEndpoint } from "./lib/screenStreamCommand";

/** localStorage 键名：记录侧栏收起状态（与原型一致）。 */
const SIDEBAR_KEY = "smartc2.sidebar";

/** 路由键 → HashRouter 路径 的映射（6 个主导航 + 2 个深链路由）。 */
const ROUTE_BY_KEY: Record<string, string> = {
  overview: "/",
  remote: "/remote",
  listener: "/listeners",
  payload: "/payloads",
  loot: "/loot",
  settings: "/settings",
  // 运行日志（Statusbar 弹层）与脚本仓库（远程页侧栏）不再占主导航，
  // 仍保留深链路由，供这两处跳转。
  logs: "/logs",
  scripts: "/scripts",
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
 * 全局状态栏：左侧是本机 Core 的实时运行信息，右侧是「运行日志」入口与版本号。
 * 数据全部取 useServerStatus 的健康快照，不额外发请求；位于 .app 最外层底部，高 30px。
 *
 * 为什么计数要区分「未知」：快照初始值就是 0，断线后还会保留上一轮数字。
 * 直接把 0 画出来等于把「没拿到」讲成「零个」，所以未连上时统一显示破折号。
 */
function StatusBar({ status, onOpenLogs }: { status: ServerStatus; onOpenLogs: () => void }) {
  // 只有健康检查成功时计数才可信（见上方注释）
  const countsKnown = status.connected === true;
  // 计数文案：未知显示 —；已知时 0 也是真实值，照实显示
  const agentCountText = countsKnown ? String(status.agentsActive) : "—";
  const listenerCountText = countsKnown
    ? `${status.listenersRunning}/${status.listenersTotal}`
    : "—";

  // 连接态：三种取值必须可区分，避免把「探测中」误读成「未连接」
  let connectionText: string;
  let connectionTitle: string;
  if (status.connected === true) {
    connectionText = "Core 已连接";
    connectionTitle = "本机 Core 健康检查正常，每 8 秒自动刷新";
  } else if (status.connected === false) {
    connectionText = "Core 未连接";
    connectionTitle = status.error
      ? `本机 Core 健康检查失败：${status.error}`
      : "本机 Core 健康检查失败";
  } else {
    connectionText = "Core 探测中";
    connectionTitle = "本机 Core 尚未返回首次健康检查结果";
  }

  return (
    <footer className="statusbar">
      <div className="statusbar-left">
        <span
          className={status.connected === true ? "statusbar-item is-online" : "statusbar-item"}
          title={connectionTitle}
        >
          {connectionText}
        </span>
        <span className="statusbar-item" title="在线 agent 数（最近心跳未超时）">
          在线 <span className="mono">{agentCountText}</span>
        </span>
        <span className="statusbar-item" title="运行中的监听器数 / 监听器总数">
          监听 <span className="mono">{listenerCountText}</span>
        </span>
        {/* 端口为 null 表示核心未通告屏幕通道：整项不渲染，绝不写 0 */}
        {status.screenUdpPort !== null ? (
          <span
            className="statusbar-item"
            title={
              status.screenUdpHost
                ? `屏幕流 UDP 通道 ${status.screenUdpHost}:${status.screenUdpPort}`
                : `屏幕流 UDP 通道端口 ${status.screenUdpPort}`
            }
          >
            屏幕 <span className="mono">{status.screenUdpPort}</span>
          </span>
        ) : null}
      </div>
      <div className="status-right">
        <button
          type="button"
          className="statusbar-link"
          aria-label="打开运行日志"
          onClick={onOpenLogs}
        >
          运行日志
        </button>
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

  // 全局快捷键：Ctrl+J 切换右侧 AI 面板，Ctrl+Shift+J 进入全屏态。
  // 输入框 / 文本域 / 可编辑区域里的同组合键原样放行，避免抢输入法或编辑器快捷键。
  // 面板与外壳解耦，只通过 window 自定义事件通信（面板侧监听同名事件）。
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
        window.dispatchEvent(new CustomEvent("smartlink:ai-panel:fullscreen"));
      } else {
        window.dispatchEvent(new CustomEvent("smartlink:ai-panel:toggle"));
      }
      event.preventDefault();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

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

  // 当前高亮导航键：路由反查；未命中（终端 / 文件 / 屏幕 / 深链页）则不高亮任何项
  const activeKey = KEY_BY_ROUTE[location.pathname] ?? "";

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
        />
        <main className="main">
          <div className="content">
            <Routes>
              <Route path="/" element={<Overview onOpenDrawer={setDrawerRow} />} />
              {/* 远程控制：顶部协议标签 + 左右分栏（M1.6 空壳，内容 M2/M4/M5 再填） */}
              <Route path="/remote" element={<RemotePage />} />
              {/* 交互终端：从会话抽屉进入，侧栏无对应项 */}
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
              {/* 脚本仓库：不再占主导航，保留深链供远程页侧栏跳转 */}
              <Route path="/scripts" element={<Scripts />} />
              {/* 运行日志：不再占主导航，保留深链供状态栏弹层跳转 */}
              <Route path="/logs" element={<Logs />} />
              {/* 抓取结果：浏览 agent 上传的文件 / 凭据，支持预览与另存 */}
              <Route path="/loot" element={<Loot />} />
              {/* 系统设置：模型服务 / 技能工具 / MCP / 界面 / 关于诊断五个页签 */}
              <Route path="/settings" element={<SettingsPage />} />
            </Routes>
          </div>
        </main>
        {/* 右侧 AI 面板：与路由 outlet 平级、不参与路由；宽度 / 收起态 / 全屏由面板自管 */}
        <AiPanel />
      </div>
      <StatusBar status={status} onOpenLogs={() => handleNavigate("logs")} />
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