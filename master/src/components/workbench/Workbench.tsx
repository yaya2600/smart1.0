// 统一工作台：把已打开的 SSH / RDP 会话与 Agent 管理视图收进同一级标签条，
// 二级标签按协议切换视图（Agent 四页 / SSH 两页 / RDP 画面占满）。
// 会话轮询在 useRemoteSessions，选中态与二级标签只在这里维护；SessionPane 保持无状态渲染，
// 这样标签条、状态条、内容舞台三层可以各自独立替换，不把轮询逻辑再散回组件里。
import { useEffect, useMemo, useRef, useState } from "react";
import { SessionPane } from "../remote/SessionPane";
import { useRemoteSessions } from "../remote/useRemoteSessions";
import { useToast } from "../ui/toast";
import { remoteErrorText } from "../../pages/remote/useRemoteTargets";
import {
  AGENT_KEY_PREFIX,
  SESSION_KEY_PREFIX,
  SESSION_STATE_TEXT,
  clampSubTab,
  parseWorkbenchTabKey,
  resolveSelectedSessionId,
  sessionLabel,
  shouldAutoCloseDock,
  subTabsFor,
  type AgentTab,
  type SubTabId,
} from "../../lib/workbenchTabs";
import type { RemoteSessionInfo } from "../../lib/remoteApi";
import type { ScreenUdpEndpoint } from "../../lib/screenStreamCommand";
import { setWorkbenchFocus } from "../../lib/workbenchFocusStore";
import { matchWorkbenchShortcut, nextTabKey } from "../../lib/workbenchShortcuts";
import { AgentPane } from "./AgentPane";
import { SessionShell } from "./SessionShell";
import type { WorkbenchTab } from "./SessionToolbar";
import type { WorkbenchStatus } from "./SessionStatusBar";
import type { ScreenFooterProps } from "../../pages/screen/ScreenFooter";

export interface WorkbenchProps {
  /** 会话坞当前是否打开可见；false 时透传给子舞台停推流/停音频/停剪贴板，避免隐藏空转 */
  active: boolean;
  /** 刚建立的会话 id；消费后回调清空，避免重挂载时重复选中 */
  sessionId: number | null;
  /** 消费待选会话 id */
  onConsumed: () => void;
  /** 是否正在 remote_open；为真时先显示骨架而不是空态 */
  connecting: boolean;
  /** 是否处于全屏布局 */
  fullscreen: boolean;
  /** 切换全屏 */
  onToggleFullscreen: () => void;
  /** 远程目标右键「文件管理」时直接落到 SFTP，其余情况默认终端 */
  initialTab?: "terminal" | "sftp";
  /** 已打开的 Agent 一级标签 */
  agentTabs: AgentTab[];
  /** 当前选中的 Agent 标签 id；null 表示工作台在看会话 */
  agentTab: string | null;
  /** Agent 当前二级标签 */
  agentSub: SubTabId;
  /** 点 Agent 一级标签 */
  onSelectAgentTab: (id: string) => void;
  /** 点 SSH/RDP 远程会话一级标签（清空父级 agentTab 选中态） */
  onSelectSessionTab: () => void;
  /** 关 Agent 一级标签（只收视图，不下发停机） */
  onCloseAgentTab: (id: string) => void;
  /** 切 Agent 二级标签 */
  onAgentSubTabChange: (id: SubTabId) => void;
  /** 屏幕流 UDP 端点，透传给 Agent 的桌面视图 */
  screenUdpEndpoint?: ScreenUdpEndpoint;
  /** 暂隐工作台回到会话列表（不关闭已打开的会话标签） */
  onHideDock?: () => void;
  /** 所有标签都关掉时收起会话坞 */
  onCloseDock: () => void;
  /** 正在执行一键重连的旧会话 id */
  reconnectingSessionId?: number | null;
  /** SSH 断线后发起一键重连（成功后由 Workbench 顺手关掉旧的断线会话） */
  onReconnectSession?: (session: RemoteSessionInfo) => Promise<number | null>;
}

/** 渲染统一工作台。 */
export function Workbench({
  active,
  sessionId,
  onConsumed,
  connecting,
  fullscreen,
  onToggleFullscreen,
  initialTab,
  agentTabs,
  agentTab,
  agentSub,
  onSelectAgentTab,
  onSelectSessionTab,
  onCloseAgentTab,
  onAgentSubTabChange,
  screenUdpEndpoint,
  onHideDock,
  onCloseDock,
  reconnectingSessionId = null,
  onReconnectSession,
}: WorkbenchProps) {
  const { sessions, synced, close, refresh } = useRemoteSessions();
  const showToast = useToast();
  const [selectedId, setSelectedId] = useState<number | null>(null);
  // 等待快照落地的新建会话 id（W11）：在 remote:sessions 推来之前保住选中态，不被回退到 sessions[0]。
  const [pendingSelectId, setPendingSelectId] = useState<number | null>(null);
  // 用户最近选的二级标签：切到别的会话再切回来时按协议夹取，能恢复同协议下的原视图。
  const [subChoice, setSubChoice] = useState<SubTabId | null>(null);
  // 桌面监控页上抛的实时指标：与底部工作台状态条合并成单行展示。
  const [screenMetrics, setScreenMetrics] = useState<ScreenFooterProps | null>(null);
  // 已消费的待选 id：initialTab 之后单独变化时不能再重置二级标签，只有新会话才落点。
  const consumedRef = useRef<number | null>(null);

  useEffect(() => {
    if (sessionId === null) {
      // 清空已消费记录：同一台 RDP 主机复用相同 sessionId 再次打开时仍能触发选中与刷新。
      consumedRef.current = null;
      return;
    }
    if (consumedRef.current === sessionId) return;
    consumedRef.current = sessionId;
    setPendingSelectId(sessionId);
    setSelectedId(sessionId);
    // 右键「文件管理」建 SSH 会话时直接落文件页；RDP 没有二级标签，clamp 会兜底成 null。
    setSubChoice(initialTab === "sftp" ? "files" : "terminal");
    // 兜底拉一次快照，防极端情况下事件先于订阅到达。
    void refresh();
    onConsumed();
  }, [sessionId, initialTab, onConsumed, refresh]);

  // 会话被关掉或新快照回来时收敛选中态；若 pendingSelectId 尚未落地则保住选中态（W11）。
  useEffect(() => {
    const resolved = resolveSelectedSessionId({ sessions, selectedId, pendingSelectId });
    if (resolved.selectedId !== selectedId) setSelectedId(resolved.selectedId);
    if (resolved.pendingSelectId !== pendingSelectId) setPendingSelectId(resolved.pendingSelectId);
  }, [sessions, selectedId, pendingSelectId]);

  const selected = sessions.find((s) => s.sessionId === selectedId) ?? sessions[0] ?? null;
  const activeAgent = agentTab === null ? null : (agentTabs.find((item) => item.id === agentTab) ?? null);
  // Agent 选中态优先于会话：同一时刻只有一个一级标签可见
  const protocol = agentTab !== null ? "agent" : (selected?.protocol ?? null);
  const subTab =
    protocol === null
      ? null
      : protocol === "agent"
        ? clampSubTab("agent", agentSub)
        : clampSubTab(protocol, subChoice);

  const selectedKey =
    agentTab !== null
      ? `${AGENT_KEY_PREFIX}${agentTab}`
      : selected === null
        ? ""
        : `${SESSION_KEY_PREFIX}${selected.sessionId}`;

  const tabs = useMemo<WorkbenchTab[]>(
    () => [
      ...agentTabs.map((item) => ({
        key: `${AGENT_KEY_PREFIX}${item.id}`,
        label: item.host,
        hint: item.host,
        protocol: "agent" as const,
        state: "ready" as const,
        closable: true,
      })),
      ...sessions.map((s) => ({
        key: `${SESSION_KEY_PREFIX}${s.sessionId}`,
        label: sessionLabel(s),
        hint: `${s.host}:${s.port} · ${SESSION_STATE_TEXT[s.state]}`,
        protocol: s.protocol,
        state: s.state,
        closable: true,
      })),
    ],
    [agentTabs, sessions],
  );

  // 标签全部关掉且不在连接/待选中：收起会话坞，不留一块空舞台（无 hadTabRef 竞态）
  useEffect(() => {
    if (
      shouldAutoCloseDock({
        active,
        connecting,
        synced,
        tabCount: tabs.length,
        pendingSessionId: sessionId ?? pendingSelectId,
      })
    ) {
      onCloseDock();
    }
  }, [active, connecting, synced, tabs.length, sessionId, pendingSelectId, onCloseDock]);

  // 同步当前工作台焦点到 workbenchFocusStore，供右侧 AI 副驾驶与动态工具裁剪消费（WP-2.1）。
  useEffect(() => {
    if (!active) {
      setWorkbenchFocus({ kind: "none" });
      return;
    }
    if (activeAgent !== null) {
      setWorkbenchFocus({
        kind: "agent",
        agentId: activeAgent.id,
        host: activeAgent.host,
        subTab: clampSubTab("agent", agentSub) ?? "terminal",
      });
      return;
    }
    if (selected !== null) {
      if (selected.protocol === "ssh") {
        setWorkbenchFocus({
          kind: "ssh",
          sessionId: selected.sessionId,
          host: selected.host,
          port: selected.port,
          subTab: clampSubTab("ssh", subChoice),
        });
      } else {
        setWorkbenchFocus({
          kind: "rdp",
          sessionId: selected.sessionId,
          host: selected.host,
          port: selected.port,
        });
      }
      return;
    }
    setWorkbenchFocus({ kind: "none" });
  }, [active, activeAgent, agentSub, selected, subChoice]);

  useEffect(() => () => setWorkbenchFocus({ kind: "none" }), []);

  // 切离 Agent 桌面视图时立即清掉屏幕流指标，避免串台到其它标签页。
  useEffect(() => {
    if (!active || activeAgent === null || subTab !== "screen") {
      setScreenMetrics(null);
    }
  }, [active, activeAgent, subTab]);

  // 状态条只放当前选中事实、桌面流实时指标（如有）与固定快捷键提示；地址用 host，和列表口径一致。
  const status = useMemo<WorkbenchStatus>(
    () =>
      activeAgent !== null
        ? {
            protocol: "agent",
            address: activeAgent.host,
            state: "ready",
            hint: "关闭标签只收起视图，不会结束 Agent · Ctrl+Tab 切换 · Ctrl+W 关闭 · Alt+1…9 直达 · Ctrl+Shift+F 全屏",
            screenMetrics: subTab === "screen" ? screenMetrics : null,
          }
        : {
            protocol,
            address: selected === null ? "" : `${selected.host}:${selected.port}`,
            state: selected?.state ?? null,
            hint: "Ctrl+Tab 切换 · Ctrl+W 关闭 · Alt+1…9 直达 · Ctrl+Shift+F 全屏 · 右键列表可连接 / 编辑 / 删除",
            screenMetrics: null,
          },
    [activeAgent, protocol, screenMetrics, selected, subTab],
  );

  const handleSelect = (key: string) => {
    const parsed = parseWorkbenchTabKey(key);
    if (parsed === null) return;
    // 用户显式切换标签时放弃先前的待选目标，始终以用户最新点击为准。
    setPendingSelectId(null);
    if (parsed.kind === "agent") {
      onSelectAgentTab(parsed.id);
      return;
    }
    setSelectedId(parsed.sessionId);
    // 必须同时清空父级 agentTab，否则 Agent 层优先级更高，点远程页签毫无反应。
    onSelectSessionTab();
  };

  const handleClose = (key: string) => {
    const parsed = parseWorkbenchTabKey(key);
    if (parsed === null) return;
    if (parsed.kind === "agent") {
      // 关 Agent 标签只摘视图，绝不向 Agent 下发停机命令
      onCloseAgentTab(parsed.id);
      return;
    }
    if (pendingSelectId === parsed.sessionId) setPendingSelectId(null);
    void close(parsed.sessionId).catch((cause: unknown) => {
      showToast(`关闭会话失败：${remoteErrorText(cause)}`, "error");
    });
  };

  // 工作台标签快捷键：Ctrl+Tab / Ctrl+Shift+Tab 循环，Ctrl+W 关闭当前，Alt+1…9 直达。
  // 只在工作台可见时注册，并放行输入框与终端隐藏输入框；命中时阻断事件穿透到画布。
  useEffect(() => {
    if (!active) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const el = event.target as HTMLElement | null;
      // 弹窗/菜单打开时键盘归它们，不改工作台标签、不把 Ctrl+W 当关闭标签。
      if (el?.closest('[role="dialog"], [role="alertdialog"], [role="menu"]')) return;
      const action = matchWorkbenchShortcut({
        ctrlKey: event.ctrlKey,
        shiftKey: event.shiftKey,
        altKey: event.altKey,
        metaKey: event.metaKey,
        key: event.key,
        dockOpen: active,
        tabCount: tabs.length,
        targetTagName: el?.tagName ?? null,
        targetIsContentEditable: Boolean(el?.isContentEditable),
        targetIsXtermTextarea: Boolean(el?.classList?.contains("xterm-helper-textarea")),
      });
      if (action === null) return;
      event.preventDefault();
      event.stopPropagation();
      if (action.kind === "cycle") {
        const nextKey = nextTabKey(
          tabs.map((tab) => tab.key),
          selectedKey,
          action.delta,
        );
        if (nextKey !== null) handleSelect(nextKey);
        return;
      }
      if (action.kind === "select-index") {
        const target = tabs[action.index];
        if (target && target.key !== selectedKey) handleSelect(target.key);
        return;
      }
      if (selectedKey !== "") handleClose(selectedKey);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [
    active,
    tabs,
    selectedKey,
    pendingSelectId,
    onSelectAgentTab,
    onSelectSessionTab,
    onCloseAgentTab,
    close,
    showToast,
  ]);

  return (
    <SessionShell
      tabs={tabs}
      selectedKey={selectedKey}
      onSelectTab={handleSelect}
      onCloseTab={handleClose}
      onBackToList={onHideDock}
      fullscreen={fullscreen}
      onToggleFullscreen={onToggleFullscreen}
      subTabs={protocol === null ? [] : subTabsFor(protocol)}
      subTab={subTab}
      onSubTabChange={(id) => {
        if (agentTab !== null) {
          onAgentSubTabChange(id);
          return;
        }
        setSubChoice(id);
      }}
      status={status}
    >
      <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
        <div className="flex-1 min-h-0 flex-col overflow-hidden" style={{ display: agentTab === null ? "flex" : "none" }}>
          <SessionPane
            sessions={sessions}
            selectedId={selected?.sessionId ?? null}
            subTab={subTab}
            synced={synced}
            connecting={connecting}
            active={active && agentTab === null}
            reconnectingSessionId={reconnectingSessionId}
            onReconnectSession={
              onReconnectSession
                ? (session) => {
                    void onReconnectSession(session).then((nextId) => {
                      if (nextId !== null && nextId !== session.sessionId) {
                        // 新会话建立成功后清理旧断线标签，平滑接管不留僵尸页签。
                        void close(session.sessionId).catch(() => {});
                      }
                    });
                  }
                : undefined
            }
          />
        </div>
        {agentTabs.map((item) => (
          <AgentPane
            key={item.id}
            agent={item}
            subTab={agentTab === item.id ? subTab : null}
            screenUdpEndpoint={screenUdpEndpoint}
            active={active && agentTab === item.id}
            onScreenMetricsChange={agentTab === item.id ? setScreenMetrics : undefined}
          />
        ))}
      </div>
    </SessionShell>
  );
}
