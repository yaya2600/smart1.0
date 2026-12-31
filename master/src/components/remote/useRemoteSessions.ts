// 已打开远程会话的事件驱动状态源：监听后端 `remote:sessions` 推送 + 挂载首次拉取。
// 无 1s 轮询定时器；关闭会话时先乐观隐藏防竞态（W13），失败则回滚并刷新。
import { useCallback, useEffect, useRef, useState } from "react";
import { onRemoteSessions, type Unlisten } from "../../lib/events";
import { remoteApi, type RemoteSessionInfo } from "../../lib/remoteApi";
import { filterVisibleRemoteSessions, pruneDismissedSessionIds } from "../../lib/workbenchTabs";

/** 会话快照 hook 的返回值。 */
export interface RemoteSessionsApi {
  /** 当前可见会话（已过滤 closed 墓碑与用户手动关闭项）。 */
  sessions: RemoteSessionInfo[];
  /** 第一份快照是否已回来；未回来前空列表只代表「还不知道」，不能当成「没有会话」。 */
  synced: boolean;
  /** 关闭一个会话：先乐观移除防竞态，失败则回滚并抛出原始错误由调用方提示。 */
  close: (sessionId: number) => Promise<void>;
  /** 主动拉一次最新会话快照（供首屏或异常回滚时即时对账）。 */
  refresh: () => Promise<void>;
}

/**
 * 订阅已打开的远程会话快照。
 *
 * closed 是后端的终态墓碑（保留 30s）；用户主动关闭时先乐观记入 `dismissedRef`
 * 并从界面摘除，避免关闭 RPC 在途期间到来的旧快照把页签闪回来（W13）。
 */
export function useRemoteSessions(): RemoteSessionsApi {
  const [sessions, setSessions] = useState<RemoteSessionInfo[]>([]);
  const [synced, setSynced] = useState(false);
  /** 用户主动关闭的会话：过滤掉在途旧快照与后端 30s 保留期内的 closed 墓碑。 */
  const dismissedRef = useRef<Set<number>>(new Set());
  /** 卸载标记：防止组件卸载后迟到的异步响应继续 setState。 */
  const mountedRef = useRef(true);
  /** 防并发在途刷新：同一时刻只允许一个 remote_status 在飞。 */
  const inFlightRef = useRef(false);
  /** 在途期间又收到刷新请求时排队，结束后补发一轮。 */
  const queuedRef = useRef(false);
  /** 快照版本号：事件推送会递增，迟到的旧 remote_status 结果不得覆盖新推送。 */
  const snapshotSeqRef = useRef(0);

  const applySnapshot = useCallback((snapshot: RemoteSessionInfo[]) => {
    if (!mountedRef.current) return;
    pruneDismissedSessionIds(dismissedRef.current, snapshot);
    setSessions(filterVisibleRemoteSessions(snapshot, dismissedRef.current));
    setSynced(true);
  }, []);

  const refresh = useCallback(async () => {
    if (inFlightRef.current) {
      queuedRef.current = true;
      return;
    }
    inFlightRef.current = true;
    const requestSeq = snapshotSeqRef.current;
    try {
      const snapshot = await remoteApi.status();
      // 请求期间已有更新的推送或新请求：丢弃这份旧快照，避免界面回退。
      if (requestSeq !== snapshotSeqRef.current) return;
      applySnapshot(snapshot);
    } catch {
      // 首次读取失败也不阻塞界面；后续 remote:sessions 推送到达后会自动补齐。
      if (mountedRef.current) setSynced(true);
    } finally {
      inFlightRef.current = false;
      if (mountedRef.current && queuedRef.current) {
        queuedRef.current = false;
        void refresh();
      } else if (!mountedRef.current) {
        queuedRef.current = false;
      }
    }
  }, [applySnapshot]);

  useEffect(() => {
    mountedRef.current = true;
    let cancelled = false;
    let unlisten: Unlisten | null = null;

    void onRemoteSessions<RemoteSessionInfo[]>((snapshot) => {
      if (cancelled || !Array.isArray(snapshot)) return;
      snapshotSeqRef.current += 1;
      applySnapshot(snapshot);
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // 非 Tauri 预览环境下事件桥不可用，保持静默降级。
      });

    void refresh();

    return () => {
      cancelled = true;
      mountedRef.current = false;
      unlisten?.();
    };
  }, [applySnapshot, refresh]);

  const close = useCallback(
    async (sessionId: number) => {
      // 先乐观记入已关闭并摘除页签，彻底消除关闭 RPC 与快照回流之间的闪回竞态（W13）。
      dismissedRef.current.add(sessionId);
      setSessions((current) => current.filter((session) => session.sessionId !== sessionId));
      try {
        await remoteApi.close(sessionId);
      } catch (error: unknown) {
        dismissedRef.current.delete(sessionId);
        void refresh();
        throw error;
      }
    },
    [refresh],
  );

  return { sessions, synced, close, refresh };
}
