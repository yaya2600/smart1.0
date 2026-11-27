// 已打开会话区：每秒轮询 status()，选中后按协议挂载 SSH 终端或 RDP 画面。
// 轮询放在本组件而不是页面：切换视图时计时器随挂载 / 卸载自动启停，页面只做组合。
import { useCallback, useEffect, useRef, useState } from "react";
import { RdpCanvas } from "../../components/remote/RdpCanvas";
import { SshTerminal } from "../../components/remote/SshTerminal";
import { SessionTabs } from "../../components/remote/SessionTabs";
import { Button } from "../ui/button";
import { SftpPane } from "../../pages/remote/sftp/SftpPane";
import { useToast } from "../../components/ui/toast";
import { remoteApi, type RemoteSessionInfo } from "../../lib/remoteApi";
import { EmptyState } from "../../pages/remote/EmptyState";
import { remoteErrorText } from "../../pages/remote/useRemoteTargets";

/** 会话快照轮询间隔（毫秒）：契约要求 UI 每秒一次，不再加密。 */
const STATUS_POLL_INTERVAL_MS = 1000;

/**
 * 已打开会话面板。
 * @param preferredSessionId 页面刚建立会话时传入的 id；变化后立刻选中，切回会话视图也能接上
 * @param onPreferredConsumed 消费掉待选 id，父页置空后不再反复尝试选中一个已被关掉的会话
 * @param connecting 页面正在 remote_open；快照还没回来时先显示骨架，而不是「还没有会话」空态
 * @param initialTab SSH 会话初始落点：右键「文件管理」时直接开 SFTP，其余默认终端
 */
export function SessionPane({
  preferredSessionId,
  onPreferredConsumed,
  connecting = false,
  initialTab = "terminal",
}: {
  preferredSessionId: number | null;
  onPreferredConsumed: () => void;
  connecting?: boolean;
  initialTab?: "terminal" | "sftp";
}) {
  const [sessions, setSessions] = useState<RemoteSessionInfo[]>([]);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  /** 第一份快照是否已经回来；未回来前空列表只是「还不知道」，不能当成「没有会话」。 */
  const [synced, setSynced] = useState(false);
  const toast = useToast();
  /** 出现过的会话 id；只有「见过又消失」才清选中，避免刚建会话还没进快照就被清掉。 */
  const seenIdsRef = useRef<Set<number>>(new Set());
  /** 用户主动关闭的会话：过滤掉后端可能残留的 closed 快照，关掉的标签不再自己回来。 */
  const dismissedRef = useRef<Set<number>>(new Set());

  const refresh = useCallback(async () => {
    try {
      const snapshot = await remoteApi.status();
      // closed 是后端的终态墓碑：remote_close 不删行，快照会一直返回它，必须在前端过滤掉；
      // 用户主动关掉的 id 也过滤，防止后端重启后旧快照把标签带回来。
      const visible = snapshot.filter(
        (session) =>
          session.state !== "closed" && !dismissedRef.current.has(session.sessionId),
      );
      const idSet = new Set(visible.map((session) => session.sessionId));
      setSelectedId((current) =>
        current !== null && !idSet.has(current) && seenIdsRef.current.has(current) ? null : current,
      );
      seenIdsRef.current = idSet;
      setSessions(visible);
    } catch {
      // 状态轮询失败不弹 Toast：后端重启或会话全关都可能是空快照，下一轮会自动恢复。
    } finally {
      // 无论成功失败都算「问过一次了」，避免骨架在持续失败时永远转圈。
      setSynced(true);
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), STATUS_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [refresh]);

  // 页面刚建立会话时把 id 交进来：先选中，等第一次快照回来就能直接看到画面。
  // 消费后立即通知父页清空，避免下次进入会话视图时选中一个已经关闭的旧 id。
  useEffect(() => {
    if (preferredSessionId === null) return;
    setSelectedId(preferredSessionId);
    onPreferredConsumed();
  }, [preferredSessionId, onPreferredConsumed]);

  // 没有选中项时自动落到第一条：切回视图或关掉当前标签后都不需要用户再点一次。
  useEffect(() => {
    if (selectedId === null && sessions.length > 0) setSelectedId(sessions[0].sessionId);
  }, [selectedId, sessions]);

  const handleClose = async (sessionId: number) => {
    try {
      await remoteApi.close(sessionId);
      dismissedRef.current.add(sessionId);
      setSessions((current) => current.filter((session) => session.sessionId !== sessionId));
      setSelectedId((current) => (current === sessionId ? null : current));
    } catch (cause) {
      toast(remoteErrorText(cause), "error");
    }
  };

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
    return (
      <EmptyState
        title="还没有打开的会话"
        description="在列表里点「连接」，会话会出现在这里。"
      />
    );
  }

  // 快照刚回来或当前标签刚被关掉时 selectedId 可能还没落定，先落到第一条，
  // 保证总有至少一个实例可见，不会所有标签都 display:none 而空出一帧。
  const selected = sessions.find((session) => session.sessionId === selectedId) ?? sessions[0] ?? null;

  return (
    <>
      <SessionTabs
        sessions={sessions}
        selectedId={selected?.sessionId ?? null}
        onSelect={setSelectedId}
        onClose={(sessionId) => void handleClose(sessionId)}
      />
      <div className="remote-session-stage">
        {sessions.map((session) => {
          const isActive = session.sessionId === selected?.sessionId;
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
              {session.protocol === "ssh" ? (
                <SshSessionView
                  sessionId={session.sessionId}
                  active={isActive}
                  initialTab={initialTab}
                  // key 带 sessionId 保证每个会话独立，带 initialTab 让父级换落点时重置子视图；
                  // initialTab 不变时 key 稳定，终端缓冲与 SFTP 目录状态照旧保留。
                  key={`${session.sessionId}-${initialTab}`}
                />
              ) : (
                <RdpCanvas sessionId={session.sessionId} active={isActive} />
              )}
            </div>
          );
        })}
      </div>
    </>
  );
}

/**
 * SSH 会话双视图：终端 / SFTP。
 * 两个面板常驻挂载，只用 display 切显隐，终端缓冲与 SFTP 目录状态都不会丢。
 */
function SshSessionView({
  sessionId,
  active,
  initialTab,
}: {
  sessionId: number;
  active: boolean;
  /** 首帧落在哪个子视图；之后用户点标签切换由 setSub 接管 */
  initialTab: "terminal" | "sftp";
}) {
  const [sub, setSub] = useState<"terminal" | "sftp">(initialTab);
  const terminalActive = active && sub === "terminal";
  const sftpActive = active && sub === "sftp";
  return (
    <>
      <div className="remote-tabstrip" role="tablist" aria-label="SSH 视图">
        <Button
          size="sm"
          variant={sub === "terminal" ? "soft" : "ghost"}
          className={sub === "terminal" ? "remote-tab is-active" : "remote-tab"}
          role="tab"
          aria-selected={sub === "terminal"}
          onClick={() => setSub("terminal")}
        >
          终端
        </Button>
        <Button
          size="sm"
          variant={sub === "sftp" ? "soft" : "ghost"}
          className={sub === "sftp" ? "remote-tab is-active" : "remote-tab"}
          role="tab"
          aria-selected={sub === "sftp"}
          onClick={() => setSub("sftp")}
        >
          SFTP
        </Button>
      </div>
      <div
        style={{
          display: terminalActive ? "flex" : "none",
          flex: "1 1 0",
          minHeight: 0,
          flexDirection: "column",
          overflow: "hidden",
        }}
      >
        <SshTerminal sessionId={sessionId} active={terminalActive} />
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
        <SftpPane sessionId={sessionId} active={sftpActive} />
      </div>
    </>
  );
}