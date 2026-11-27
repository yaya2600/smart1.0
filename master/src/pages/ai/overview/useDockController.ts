// 会话坞状态机：打开 / 全屏 / 落点页签 / 最近连接目标全部收在这里，
// 让首页只保留列表编排；Ctrl+Shift+F 也在这里注册。
import { useCallback, useEffect, useState } from "react";
import type { RemoteTarget } from "../../../lib/remoteApi";

/** 会话坞的初始落点：终端或 SFTP。 */
export type DockTab = "terminal" | "sftp";

/** 远程连接实现（由 useRemoteTargetActions 提供）。 */
type ConnectFn = (target: RemoteTarget, onSession: (sessionId: number) => void) => Promise<void>;

interface Options {
  /** 发起连接；成功后回调会话 id，由本 hook 挂进坞。 */
  connect: ConnectFn;
}

/** 会话坞控制面。 */
export function useDockController({ connect }: Options) {
  const [sessionId, setSessionId] = useState<number | null>(null);
  const [open, setOpen] = useState(false);
  const [full, setFull] = useState(false);
  const [tab, setTab] = useState<DockTab>("terminal");
  // 最近一次连上的目标 id：活动窗口用它区分「已连接 / 未连接」
  const [connectedTargetId, setConnectedTargetId] = useState<number | null>(null);

  /** 连接远程目标：先定落点页签，再发起 remote_open，成功后把会话挂进坞。 */
  const openTarget = useCallback(
    (target: RemoteTarget, nextTab: DockTab) => {
      setTab(nextTab);
      void connect(target, (nextSessionId) => {
        setSessionId(nextSessionId);
        setOpen(true);
        setConnectedTargetId(target.id);
      });
    },
    [connect],
  );

  /** 只开终端落点：表格行点击与右键「连接」共用。 */
  const connectTerminal = useCallback(
    (target: RemoteTarget) => openTarget(target, "terminal"),
    [openTarget],
  );

  /** 会话坞消费掉待选 id 后置空，避免重新挂载时反复选中已关闭的会话。 */
  const consumePreferred = useCallback(() => setSessionId(null), []);

  const toggleFull = useCallback(() => setFull((prev) => !prev), []);

  // Ctrl+Shift+F 切换全屏：输入框内不抢快捷键，避免打断中文输入
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!event.ctrlKey || !event.shiftKey || event.key.toLowerCase() !== "f") return;
      const el = event.target as HTMLElement | null;
      if (
        el !== null &&
        (el.tagName === "INPUT" ||
          el.tagName === "TEXTAREA" ||
          el.tagName === "SELECT" ||
          el.isContentEditable)
      ) {
        return;
      }
      event.preventDefault();
      setOpen(true);
      setFull((prev) => !prev);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const splitClass = open
    ? full
      ? "overview-split is-dock is-full"
      : "overview-split is-dock"
    : "overview-split";

  return {
    sessionId,
    open,
    full,
    tab,
    connectedTargetId,
    openTarget,
    connectTerminal,
    consumePreferred,
    toggleFull,
    splitClass,
  };
}
