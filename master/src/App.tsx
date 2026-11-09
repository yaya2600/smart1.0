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
import { Operators } from "./pages/Operators";
import { Credentials } from "./pages/Credentials";
import { Audit } from "./pages/Audit";
import { AiChat } from "./pages/AiChat";
import { Knowledge } from "./pages/Knowledge";
import { Settings } from "./pages/Settings";
import { About } from "./pages/About";
import { Graph } from "./pages/Graph";
import { Scripts } from "./pages/Scripts";
import { SessionDrawer } from "./components/SessionDrawer";
import type { SessionRecord } from "./lib/sessionTypes";
import { useToast } from "./components/ui/toast";
import {
  AUTO_PINNED_FINGERPRINT_KEY,
  applyConnection,
  fetchConnection,
  loadConnection,
  saveConnection,
} from "./lib/apiClient";
import type { ServerConnection } from "./lib/apiClient";
import { parseEndpoint } from "./lib/connectionInfo";
import { useServerStatus } from "./lib/useServerStatus";
import { useNavCounts } from "./lib/useNavCounts";
import { APP_DISPLAY_VERSION } from "./lib/version";
import type { ServerStatus } from "./lib/useServerStatus";
import { normalizeScreenUdpEndpoint } from "./lib/screenStreamCommand";

/** localStorage 键名：记录侧栏收起状态（与原型一致）。 */
const SIDEBAR_KEY = "smartc2.sidebar";

/** 侧边导航路由键 → HashRouter 路径 的映射（10 个主导航 + 2 个底部项）。 */
const ROUTE_BY_KEY: Record<string, string> = {
  overview: "/",
  listener: "/listeners",
  payload: "/payloads",
  credential: "/credentials",
  graph: "/graph",
  operator: "/operators",
  audit: "/audit",
  aiChat: "/ai-chat",
  knowledge: "/knowledge",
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
 * 全局状态栏：左侧「已连接 + teamserver 地址 + 实测延迟」，右侧版本号。
 * Agent / 监听 / 操作员 / 运行时长已按要求移除。
 * 位于 .app 最外层底部，高度 30px（原型 CSS .statusbar）。
 */
function StatusBar({
  status,
  connection,
}: {
  status: ServerStatus;
  connection: ServerConnection;
}) {
  // 连接地址解析：主机、端口、协议
  const endpoint = parseEndpoint(connection.baseUrl);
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
        <span className="mono">
          {endpoint.host}
          {endpoint.port ? `:${endpoint.port}` : ""}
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
  // 当前连接配置：设置页保存后由 setConnection 更新，侧栏与状态栏订阅同一份值
  const [connection, setConnection] = useState<ServerConnection>(loadConnection);
  // 全局提示：启动自检固定证书指纹后给用户一次可见反馈
  const toast = useToast();
  // teamserver 实时状态：健康检查 + 监听器 + 操作员，8 秒一轮
  const status = useServerStatus();
  // 屏幕流 UDP 端点：从健康检查的 screen_udp_port / screen_udp_host 归一化。
  // 必须 useMemo：Screen 的启动 effect 以该对象为依赖，每次渲染新建对象会重复下发 2590。
  const screenUdpEndpoint = useMemo(
    () => normalizeScreenUdpEndpoint(status.screenUdpPort, status.screenUdpHost),
    [status.screenUdpPort, status.screenUdpHost],
  );
  // 侧栏徽章：载荷/凭据/审计来自真实接口，图谱来自健康检查，脚本来自本机
  const navCounts = useNavCounts(status);

  // 启动时把连接配置同步给 Rust 侧。
  //
  // 顺序很重要：localStorage 属于 WebView profile，换 profile 或重装
  // WebView2 后会被清空；此时若直接写入前端默认值，会把 Rust 从
  // connection.json 恢复出来的真实配置覆盖掉，用户就会看到又连回了
  // 127.0.0.1。所以先判断 localStorage 是否有值，没有就先取 Rust 的
  // 持久化配置，再补写回 localStorage。
  useEffect(() => {
    void (async () => {
      try {
        // 磁盘配置是权威来源：先取 Rust 侧读到的 connection.json，
        // 避免换 WebView profile 后 localStorage 里的旧默认值反过来
        // 覆盖掉用户真正保存的 VPS 地址。
        const saved = await fetchConnection();
        if (saved) {
          saveConnection(saved);
          setConnection(saved);
          await applyConnection(saved);
          return;
        }
      } catch {
        // 浏览器预览没有 Tauri 运行时：回落到 localStorage / 默认配置
      }
      await applyConnection(connection).catch(() => {
        // 浏览器预览没有 Tauri 运行时：忽略，状态栏会给出未连接提示
      });
    })();
    // 只在首次挂载执行：后续变更由设置页显式调用 applyConnection
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 启动自检若自动固定过自签证书指纹，提示一次并清除标记。
  // 这是首次连接自签 teamserver 的安全决策：指纹取自本次 TLS 握手，
  // 用户之后可在设置页清空指纹退回系统 CA 校验。
  useEffect(() => {
    let pinned: string | null = null;
    try {
      pinned = window.sessionStorage.getItem(AUTO_PINNED_FINGERPRINT_KEY);
      if (pinned) {
        window.sessionStorage.removeItem(AUTO_PINNED_FINGERPRINT_KEY);
      }
    } catch {
      // sessionStorage 不可用时静默：不显示提示，但连接本身不受影响
    }
    if (pinned) {
      toast(`已自动读取并固定服务器证书指纹：${pinned}`, "info");
    }
    // 只在挂载时执行一次
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 订阅 Rust 侧连接变化：任何调用 save_connection 的地方都会广播，
  // 这里统一回填 state，避免侧栏信息卡与状态栏继续显示旧地址。
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const stop = await listen<{
          base_url: string;
          api_key: string;
          cert_fingerprint?: string | null;
        }>("connection-changed", (event) => {
          setConnection({
            baseUrl: event.payload.base_url,
            apiKey: event.payload.api_key,
            certFingerprint: event.payload.cert_fingerprint ?? "",
          });
        });
        if (cancelled) {
          stop();
        } else {
          unlisten = stop;
        }
      } catch {
        // 非 Tauri 环境没有事件系统：设置页仍通过 onSaved 直接更新 state
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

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
      <Titlebar onToggleNav={() => setMobileOpen((prev) => !prev)} />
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
              {/* 交互终端：从会话抽屉进入，侧栏无对应项（原型导航固定 8 项） */}
              <Route
                path="/terminal"
                element={<Terminal initialAgentId={terminalAgentId} />}
              />
              {/* 文件传输：本地 / 远端双栏 + 传输历史，从会话抽屉进入 */}
              <Route path="/files" element={<Files initialAgentId={filesAgentId} />} />
              {/* 屏幕监控：订阅 agent 的 H.264 实时桌面，从会话抽屉进入 */}
              <Route
                path="/screen"
                element={
                  <Screen
                    initialAgentId={screenAgentId}
                    screenUdpEndpoint={screenUdpEndpoint}
                  />
                }
              />
              {/* 监听管理：真实列表 */}
              <Route path="/listeners" element={<Listeners />} />
              <Route path="/payloads" element={<Payloads />} />
              <Route path="/credentials" element={<Credentials />} />
              <Route path="/graph" element={<Graph />} />
              <Route path="/operators" element={<Operators />} />
              <Route path="/audit" element={<Audit />} />
              {/* AI 对话：自然语言驱动 teamserver 自带 AI，危险动作在此确认 */}
              <Route path="/ai-chat" element={<AiChat />} />
              {/* 知识库：会话蒸馏候选经人工确认后入库的长期经验 */}
              <Route path="/knowledge" element={<Knowledge />} />
              <Route path="/scripts" element={<Scripts />} />
              <Route
                path="/settings"
                element={
                  <Settings
                    connection={connection}
                    status={status}
                    onSaved={setConnection}
                    onRefreshStatus={status.refresh}
                  />
                }
              />
              <Route path="/about" element={<About status={status} connection={connection} />} />
            </Routes>
          </div>
        </main>
      </div>
      <StatusBar status={status} connection={connection} />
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
