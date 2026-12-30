// 会话内容舞台：只渲染当前选中会话的终端 / SFTP / RDP 画面，不持有轮询与标签状态。
// 轮询已上移到 useRemoteSessions（由 Workbench 调用），标签条在 SessionShell 里；
// 这里保持「所有会话常驻挂载、只切 display」的旧行为，切回来不丢终端缓冲。
import { Suspense, lazy } from "react";
import { EmptyState } from "../../pages/remote/EmptyState";
import type { RemoteSessionInfo } from "../../lib/remoteApi";
import type { SubTabId } from "../../lib/workbenchTabs";
import { remoteThumbKey } from "../../lib/remoteThumbnails";

// 重交互视图按需加载：未打开 SSH/RDP 会话时不下载 xterm 与 RDP WebGL 代码块。
const RdpCanvas = lazy(() => import("../../components/remote/RdpCanvas").then((m) => ({ default: m.RdpCanvas })));
const SshTerminal = lazy(() =>
  import("../../components/remote/SshTerminal").then((m) => ({ default: m.SshTerminal })),
);
const SftpPane = lazy(() => import("../../pages/remote/sftp/SftpPane").then((m) => ({ default: m.SftpPane })));

export interface SessionPaneProps {
  /** 当前可见会话（已过滤 closed 墓碑） */
  sessions: RemoteSessionInfo[];
  /** 当前选中的会话；为 null 时落到第一条 */
  selectedId: number | null;
  /** 二级标签；SSH 用 files 落 SFTP，其余落终端 */
  subTab: SubTabId | null;
  /** 第一份快照是否已回来 */
  synced: boolean;
  /** 是否正在 remote_open；为真时先显示骨架而不是空态 */
  connecting: boolean;
  /** 会话舞台是否可见：Agent 标签接管时传 false，隐藏的终端与画面停止后台轮询 */
  active?: boolean;
  /** 正在执行一键重连的旧会话 id */
  reconnectingSessionId?: number | null;
  /** SSH 会话断线后触发一键重连（WP-3.2） */
  onReconnectSession?: (session: RemoteSessionInfo) => void;
}

/** 会话内容舞台。 */
export function SessionPane({
  sessions,
  selectedId,
  subTab,
  synced,
  connecting,
  active = true,
  reconnectingSessionId = null,
  onReconnectSession,
}: SessionPaneProps) {
  if (sessions.length === 0) {
    // 连接进行中且快照还没回来：给骨架占位，避免右栏空白让用户以为点了没反应。
    if (connecting || !synced) {
      return (
        <div className="remote-session-skeleton" role="status" aria-busy="true">
          <div className="remote-session-skeleton-bar" />
          <div className="remote-session-skeleton-bar is-short" />
          <p className="remote-hint">{connecting ? "正在建立会话…" : "正在读取会话…"}</p>
        </div>
      );
    }
    return <EmptyState title="还没有打开的会话" description="在列表里点「连接」，会话会出现在这里。" />;
  }

  // 快照刚回来或当前标签刚被关掉时 selectedId 可能还没落定，先落到第一条，
  // 保证总有至少一个实例可见，不会所有标签都 display:none 而空出一帧。
  const selected = sessions.find((session) => session.sessionId === selectedId) ?? sessions[0] ?? null;
  const sshSub: "terminal" | "files" = subTab === "files" ? "files" : "terminal";

  return (
    <div className="remote-session-stage">
      {sessions.map((session) => {
        const isActive = active && session.sessionId === selected?.sessionId;
        return (
          <div
            key={session.sessionId}
            // 所有已打开会话常驻挂载，只用 display 切显隐：xterm 实例、cursorRef 与滚动缓冲都不销毁，
            // 切回来不用从游标 0 重放缓冲，也不会闪白。
            // 隐藏时尺寸为 0，子组件的 ResizeObserver 会在重新可见时触发 fit / 重排；
            // 不能用 visibility:hidden（仍占布局，xterm 量到的尺寸会错）。
            style={{
              display: isActive ? "flex" : "none",
              flex: "1 1 0",
              minHeight: 0,
              flexDirection: "column",
              overflow: "hidden",
            }}
          >
            <Suspense fallback={null}>
              {session.protocol === "ssh" ? (
                <SshSessionView
                  session={session}
                  active={isActive}
                  sub={sshSub}
                  thumbKey={remoteThumbKey(session.protocol, session.host, session.port)}
                  reconnecting={reconnectingSessionId === session.sessionId}
                  onReconnect={onReconnectSession ? () => onReconnectSession(session) : undefined}
                />
              ) : (
                <RdpCanvas
                  sessionId={session.sessionId}
                  active={isActive && session.state !== "connecting"}
                  sessionState={session.state}
                  thumbKey={remoteThumbKey(session.protocol, session.host, session.port)}
                  reconnecting={reconnectingSessionId === session.sessionId}
                  onReconnect={onReconnectSession ? () => onReconnectSession(session) : undefined}
                />
              )}
            </Suspense>
          </div>
        );
      })}
    </div>
  );
}

/**
 * SSH 会话双视图：终端 / SFTP。
 * 两个面板常驻挂载，只用 display 切显隐，终端缓冲与 SFTP 目录状态都不会丢；
 * 二级标签条已经上移到 SessionShell，这里不再自带按钮。
 */
function SshSessionView({
  session,
  active,
  sub,
  thumbKey,
  reconnecting,
  onReconnect,
}: {
  session: RemoteSessionInfo;
  active: boolean;
  sub: "terminal" | "files";
  /** 该目标上次连接缩略图的持久化键 */
  thumbKey: string;
  reconnecting: boolean;
  onReconnect?: () => void;
}) {
  const terminalActive = active && sub === "terminal";
  const sftpActive = active && sub === "files" && session.state !== "connecting";
  return (
    <>
      <div
        style={{
          display: terminalActive ? "flex" : "none",
          flex: "1 1 0",
          minHeight: 0,
          flexDirection: "column",
          overflow: "hidden",
        }}
      >
        <SshTerminal
          sessionId={session.sessionId}
          active={terminalActive}
          sessionState={session.state}
          host={session.host}
          port={session.port}
          thumbKey={thumbKey}
          reconnecting={reconnecting}
          onReconnect={onReconnect}
        />
      </div>
      <div
        style={{
          display: sftpActive ? "flex" : "none",
          flex: "1 1 0",
          minHeight: 0,
          flexDirection: "column",
          overflow: "hidden",
        }}
      >
        <SftpPane sessionId={session.sessionId} active={sftpActive} />
      </div>
    </>
  );
}
