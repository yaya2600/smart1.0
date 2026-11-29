// 统一工作台：把已打开的 SSH / RDP 会话与 Agent 管理视图收进同一级标签条，
// 二级标签按协议切换视图（Agent 四页 / SSH 两页 / RDP 画面占满）。
// 会话轮询在 useRemoteSessions，选中态与二级标签只在这里维护；SessionPane 保持无状态渲染，
// 这样标签条、状态条、内容舞台三层可以各自独立替换，不把轮询逻辑再散回组件里。
import { useEffect, useMemo, useRef, useState } from "react";
import { SessionPane } from "../remote/SessionPane";
import { useRemoteSessions } from "../remote/useRemoteSessions";
import { useToast } from "../ui/toast";
import { remoteErrorText } from "../../pages/remote/useRemoteTargets";
import { SESSION_STATE_TEXT, clampSubTab, sessionLabel, subTabsFor, type AgentTab, type SubTabId } from "../../lib/workbenchTabs";
import type { ScreenUdpEndpoint } from "../../lib/screenStreamCommand";
import { AgentPane } from "./AgentPane";
import { SessionShell } from "./SessionShell";
import type { WorkbenchTab } from "./SessionToolbar";
import type { WorkbenchStatus } from "./SessionStatusBar";

export interface WorkbenchProps {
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
  /** 关 Agent 一级标签（只收视图，不下发停机） */
  onCloseAgentTab: (id: string) => void;
  /** 切 Agent 二级标签 */
  onAgentSubTabChange: (id: SubTabId) => void;
  /** 屏幕流 UDP 端点，透传给 Agent 的桌面视图 */
  screenUdpEndpoint?: ScreenUdpEndpoint;
  /** 所有标签都关掉时收起会话坞 */
  onCloseDock: () => void;
}

/** 一级标签键前缀：会话 `s-<sessionId>`，Agent `a-<agentId>`。 */
const SESSION_KEY_PREFIX = "s-";
const AGENT_KEY_PREFIX = "a-";

/** 把标签键还原成会话 id；键不属于会话时返回 null。 */
function sessionIdFromKey(key: string): number | null {
  if (!key.startsWith(SESSION_KEY_PREFIX)) return null;
  const parsed = Number.parseInt(key.slice(SESSION_KEY_PREFIX.length), 10);
  return Number.isFinite(parsed) ? parsed : null;
}

/** 把标签键还原成 Agent id；键不属于 Agent 时返回 null。 */
function agentIdFromKey(key: string): string | null {
  return key.startsWith(AGENT_KEY_PREFIX) ? key.slice(AGENT_KEY_PREFIX.length) : null;
}

/** 渲染统一工作台。 */
export function Workbench({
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
  onCloseAgentTab,
  onAgentSubTabChange,
  screenUdpEndpoint,
  onCloseDock,
}: WorkbenchProps) {
  const { sessions, synced, close } = useRemoteSessions();
  const showToast = useToast();
  const [selectedId, setSelectedId] = useState<number | null>(null);
  // 用户最近选的二级标签：切到别的会话再切回来时按协议夹取，能恢复同协议下的原视图。
  const [subChoice, setSubChoice] = useState<SubTabId | null>(null);
  // 已消费的待选 id：initialTab 之后单独变化时不能再重置二级标签，只有新会话才落点。
  const consumedRef = useRef<number | null>(null);

  useEffect(() => {
    if (sessionId === null || consumedRef.current === sessionId) return;
    consumedRef.current = sessionId;
    setSelectedId(sessionId);
    // 右键「文件管理」建 SSH 会话时直接落文件页；RDP 没有二级标签，clamp 会兜底成 null。
    setSubChoice(initialTab === "sftp" ? "files" : "terminal");
    onConsumed();
  }, [sessionId, initialTab, onConsumed]);

  // 会话被关掉或首份快照回来时，选中态落到第一条；否则所有视图都 display:none 会空出一帧。
  useEffect(() => {
    if (sessions.length === 0) {
      if (selectedId !== null) setSelectedId(null);
      return;
    }
    if (selectedId === null || !sessions.some((s) => s.sessionId === selectedId)) {
      setSelectedId(sessions[0].sessionId);
    }
  }, [sessions, selectedId]);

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

  // 只有「曾经出现过标签」之后，空快照才允许收起会话坞。
  // 首连时 remote_open 已经把 dock 打开，但会话列表是 1 秒轮询，此刻快照仍是空数组；
  // 若直接按 tabs.length === 0 关闭，就会把刚打开的舞台立刻收走，表现为「第一次点不弹 tab」。
  const hadTabRef = useRef(false);
  useEffect(() => {
    if (tabs.length > 0) hadTabRef.current = true;
  }, [tabs.length]);

  // 标签全部关掉且不在连接中：收起会话坞，不留一块空舞台
  useEffect(() => {
    if (hadTabRef.current && !connecting && synced && tabs.length === 0) onCloseDock();
  }, [connecting, synced, tabs.length, onCloseDock]);

  // 状态条只放当前选中事实与固定快捷键提示；地址用 host，和列表口径一致。
  const status = useMemo<WorkbenchStatus>(
    () =>
      activeAgent !== null
        ? {
            protocol: "agent",
            address: activeAgent.host,
            state: "ready",
            hint: "关闭标签只收起视图，不会结束 Agent",
          }
        : {
            protocol,
            address: selected === null ? "" : `${selected.host}:${selected.port}`,
            state: selected?.state ?? null,
            hint: "Ctrl+Shift+F 全屏 · 右键列表可连接 / 编辑 / 删除",
          },
    [activeAgent, protocol, selected],
  );

  const handleSelect = (key: string) => {
    const agentId = agentIdFromKey(key);
    if (agentId !== null) {
      onSelectAgentTab(agentId);
      return;
    }
    const target = sessionIdFromKey(key);
    if (target !== null) setSelectedId(target);
  };

  const handleClose = (key: string) => {
    const agentId = agentIdFromKey(key);
    if (agentId !== null) {
      // 关 Agent 标签只摘视图，绝不向 Agent 下发停机命令
      onCloseAgentTab(agentId);
      return;
    }
    const target = sessionIdFromKey(key);
    if (target === null) return;
    void close(target).catch((cause: unknown) => {
      showToast(`关闭会话失败：${remoteErrorText(cause)}`, "error");
    });
  };

  return (
    <SessionShell
      tabs={tabs}
      selectedKey={
        agentTab !== null
          ? `${AGENT_KEY_PREFIX}${agentTab}`
          : selected === null
            ? ""
            : `${SESSION_KEY_PREFIX}${selected.sessionId}`
      }
      onSelectTab={handleSelect}
      onCloseTab={handleClose}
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
      <div className="workbench-stage">
        <div className="workbench-session-layer" style={{ display: agentTab === null ? "flex" : "none" }}>
          <SessionPane
            sessions={sessions}
            selectedId={selected?.sessionId ?? null}
            subTab={subTab}
            synced={synced}
            connecting={connecting}
            active={agentTab === null}
          />
        </div>
        {agentTabs.map((item) => (
          <AgentPane
            key={item.id}
            agent={item}
            subTab={agentTab === item.id ? subTab : null}
            screenUdpEndpoint={screenUdpEndpoint}
            active={agentTab === item.id}
          />
        ))}
      </div>
    </SessionShell>
  );
}
