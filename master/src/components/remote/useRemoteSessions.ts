// 已打开远程会话的快照轮询：从旧 SessionPane 抽出，供工作台与任何需要会话列表的视图共用。
// 轮询放在 hook 里，组件挂载即开始、卸载即停表；页面只做组合，不自己起计时器。
import { useCallback, useEffect, useRef, useState } from "react";
import { remoteApi, type RemoteSessionInfo } from "../../lib/remoteApi";

/** 会话快照轮询间隔（毫秒）：后端契约要求 UI 每秒一次，不再加密。 */
const STATUS_POLL_INTERVAL_MS = 1000;

/** 会话快照 hook 的返回值。 */
export interface RemoteSessionsApi {
  /** 当前可见会话（已过滤 closed 墓碑与用户手动关闭项）。 */
  sessions: RemoteSessionInfo[];
  /** 第一份快照是否已回来；未回来前空列表只代表「还不知道」，不能当成「没有会话」。 */
  synced: boolean;
  /** 关闭一个会话：成功后本地立即移除，失败抛出原始错误由调用方提示。 */
  close: (sessionId: number) => Promise<void>;
  /** 主动拉一次最新会话快照（新建会话后不等 1 秒轮询，立刻把页签亮出来）。 */
  refresh: () => Promise<void>;
}

/**
 * 轮询已打开的远程会话。
 *
 * closed 是后端的终态墓碑：remote_close 不删行，快照会一直返回它，必须在前端过滤；
 * 用户主动关闭的 id 也记下来过滤，防止后端重启后旧快照把标签带回来。
 */
export function useRemoteSessions(): RemoteSessionsApi {
  const [sessions, setSessions] = useState<RemoteSessionInfo[]>([]);
  const [synced, setSynced] = useState(false);
  /** 出现过的会话 id；只有「见过又消失」才判定为消失，避免刚建会话还没进快照就被误删。 */
  const seenIdsRef = useRef<Set<number>>(new Set());
  /** 用户主动关闭的会话：过滤掉后端可能残留的 closed 快照。 */
  const dismissedRef = useRef<Set<number>>(new Set());

  const refresh = useCallback(async () => {
    try {
      const snapshot = await remoteApi.status();
      const visible = snapshot.filter(
        (session) => session.state !== "closed" && !dismissedRef.current.has(session.sessionId),
      );
      seenIdsRef.current = new Set(visible.map((session) => session.sessionId));
      setSessions(visible);
    } catch {
      // 轮询失败不提示：后端重启或会话全关都可能返回空快照，下一轮会自动恢复。
    } finally {
      // 无论成功失败都算「问过一次」，避免骨架在持续失败时永远转圈。
      setSynced(true);
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), STATUS_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const close = useCallback(async (sessionId: number) => {
    await remoteApi.close(sessionId);
    dismissedRef.current.add(sessionId);
    setSessions((current) => current.filter((session) => session.sessionId !== sessionId));
  }, []);

  return { sessions, synced, close, refresh };
}
