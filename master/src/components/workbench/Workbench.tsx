// 统一工作台：把已打开的 SSH / RDP 会话收进一级标签条，二级标签按协议切换视图。
// 会话轮询在 useRemoteSessions，选中态与二级标签只在这里维护；SessionPane 保持无状态渲染，
// 这样标签条、状态条、内容舞台三层可以各自独立替换，不把轮询逻辑再散回组件里。
import { useEffect, useMemo, useRef, useState } from "react";
import { SessionPane } from "../remote/SessionPane";
import { useRemoteSessions } from "../remote/useRemoteSessions";
import { useToast } from "../ui/toast";
import { remoteErrorText } from "../../pages/remote/useRemoteTargets";
import { clampSubTab, sessionLabel, subTabsFor, type SubTabId } from "../../lib/workbenchTabs";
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
}

/** 一级标签键前缀：会话统一用 `s-<sessionId>`，解析时按固定长度截断。 */
const SESSION_KEY_PREFIX = "s-";

/** 把标签键还原成会话 id；键不属于本工作台时返回 null。 */
function sessionIdFromKey(key: string): number | null {
  if (!key.startsWith(SESSION_KEY_PREFIX)) return null;
  const parsed = Number.parseInt(key.slice(SESSION_KEY_PREFIX.length), 10);
  return Number.isFinite(parsed) ? parsed : null;
}

/** 渲染统一工作台。 */
export function Workbench({
  sessionId,
  onConsumed,
  connecting,
  fullscreen,
  onToggleFullscreen,
  initialTab,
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
  const protocol = selected?.protocol ?? null;
  const subTab = protocol === null ? null : clampSubTab(protocol, subChoice);

  const tabs = useMemo<WorkbenchTab[]>(
    () =>
      sessions.map((s) => ({
        key: `${SESSION_KEY_PREFIX}${s.sessionId}`,
        label: sessionLabel(s),
        protocol: s.protocol,
        state: s.state,
        closable: true,
      })),
    [sessions],
  );

  // 状态条只放当前会话事实与固定快捷键提示；地址用 host:port，和列表口径一致。
  const status = useMemo<WorkbenchStatus>(
    () => ({
      protocol,
      address: selected === null ? "" : `${selected.host}:${selected.port}`,
      state: selected?.state ?? null,
      hint: "Ctrl+Shift+F 全屏 · 右键列表可连接 / 编辑 / 删除",
    }),
    [protocol, selected],
  );

  const handleClose = (key: string) => {
    const target = sessionIdFromKey(key);
    if (target === null) return;
    void close(target).catch((cause: unknown) => {
      showToast(`关闭会话失败：${remoteErrorText(cause)}`, "error");
    });
  };

  return (
    <SessionShell
      tabs={tabs}
      selectedKey={selected === null ? "" : `${SESSION_KEY_PREFIX}${selected.sessionId}`}
      onSelectTab={(key) => {
        const target = sessionIdFromKey(key);
        if (target !== null) setSelectedId(target);
      }}
      onCloseTab={handleClose}
      fullscreen={fullscreen}
      onToggleFullscreen={onToggleFullscreen}
      subTabs={protocol === null ? [] : subTabsFor(protocol)}
      subTab={subTab}
      onSubTabChange={setSubChoice}
      status={status}
    >
      <SessionPane
        sessions={sessions}
        selectedId={selected?.sessionId ?? null}
        subTab={subTab}
        synced={synced}
        connecting={connecting}
      />
    </SessionShell>
  );
}
