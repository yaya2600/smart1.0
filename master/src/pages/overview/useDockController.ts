// 会话坞状态机：打开 / 全屏 / 落点页签 / 最近连接目标 / 工作台里的 Agent 标签，
// 全部收在这里，让首页只保留列表编排；Ctrl+Shift+F 也在这里注册。
import { useCallback, useEffect, useState } from "react";
import type { RemoteTarget } from "../../lib/remoteApi";
import {
  resolveAgentTabAfterClose,
  type AgentTab,
  type SubTabId,
} from "../../lib/workbenchTabs";
import { shouldHandleDockFullscreenShortcut } from "../../lib/sshTerminalInteraction";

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
  // 工作台里的 Agent 一级标签：右键「终端 / 桌面 / 文件 / 进程管理」都往这里加
  const [agentTabs, setAgentTabs] = useState<AgentTab[]>([]);
  // 当前选中的 Agent 标签 id；与 sessionId 二选一，非空表示工作台正显示 Agent
  const [agentTab, setAgentTab] = useState<string | null>(null);
  // 当前 Agent 的二级标签落点：右键「桌面管理」打开时直接落到 screen
  const [agentSub, setAgentSub] = useState<SubTabId>("terminal");

  /** 连接远程目标：先定落点页签，再发起 remote_open，成功后把会话挂进坞。 */
  const openTarget = useCallback(
    (target: RemoteTarget, nextTab: DockTab) => {
      // 远端会话接管工作台：先摘掉 Agent 选中态，避免两个一级标签同时高亮
      setAgentTab(null);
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
  const connectTerminal = useCallback((target: RemoteTarget) => openTarget(target, "terminal"), [openTarget]);

  /** 打开某个 Agent 的管理视图：已有标签只更新主机名，不重复追加。 */
  const openAgent = useCallback((id: string, host: string, sub: SubTabId) => {
    setAgentTabs((prev) =>
      prev.some((item) => item.id === id)
        ? prev.map((item) => (item.id === id ? { ...item, host } : item))
        : [...prev, { id, host }],
    );
    setAgentTab(id);
    setAgentSub(sub);
    // 清掉会话选中态：工作台同一时刻只显示一个一级标签
    setSessionId(null);
    setOpen(true);
    // 进程管理没有独立的落点页签，落终端即可；文件管理走 SFTP 语义
    setTab(sub === "files" ? "sftp" : "terminal");
  }, []);

  /** 关闭 Agent 标签：只收起视图，绝不向 Agent 下发停机命令。 */
  const closeAgent = useCallback(
    (id: string) => {
      const remaining = agentTabs.filter((item) => item.id !== id);
      setAgentTabs(remaining);
      // 不在这里直接 setOpen(false)：若此时还有存活的 SSH/RDP 会话，清掉 agentTab 后
      // 工作台会无缝露出它们；真的所有标签都空了时由 Workbench 的 auto-close 统一收起坞。
      const nextAgent = resolveAgentTabAfterClose(agentTabs, agentTab, id);
      if (nextAgent !== agentTab) setAgentTab(nextAgent);
    },
    [agentTab, agentTabs],
  );

  /** 点 Agent 标签：切到它并清掉会话选中态。 */
  const selectAgentTab = useCallback((id: string) => {
    setAgentTab(id);
    setSessionId(null);
    setOpen(true);
  }, []);

  /** 点 SSH/RDP 会话标签：清掉 Agent 选中态，让 SessionPane 接管舞台。 */
  const selectSessionTab = useCallback(() => {
    setAgentTab(null);
  }, []);

  /** 从 AI 工具轨迹一键跳到已打开的远程会话（WP-2.2）。 */
  const focusRemoteSession = useCallback((nextSessionId: number) => {
    setAgentTab(null);
    setSessionId(nextSessionId);
    setOpen(true);
  }, []);

  /** 暂隐会话坞回到会话列表：保留已打开的 Agent / 远程标签与上下文，点「返回工作台」可秒回。 */
  const hideDock = useCallback(() => {
    setOpen(false);
    setFull(false);
  }, []);

  /** 从列表重新展开已暂隐的会话坞。 */
  const showDock = useCallback(() => {
    setOpen(true);
  }, []);

  /** 关整个会话坞：清空选中态、已连接标记与全屏（W16 / W18），下次打开不会落入全屏陷阱或旧状态。 */
  const closeDock = useCallback(() => {
    setOpen(false);
    setFull(false);
    setAgentTab(null);
    setSessionId(null);
    setConnectedTargetId(null);
  }, []);

  /** 会话坞消费掉待选 id 后置空，避免重新挂载时反复选中已关闭的会话。 */
  const consumePreferred = useCallback(() => setSessionId(null), []);

  const toggleFull = useCallback(() => setFull((prev) => !prev), []);

  // Ctrl+Shift+F 切换全屏（W16）：
  // 仅在会话坞已打开时生效；放行普通输入框与 SSH `.xterm-helper-textarea`（留给终端搜索）；
  // 命中时 stopPropagation 阻断穿透到 RDP 画布。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const el = event.target as HTMLElement | null;
      const matched = shouldHandleDockFullscreenShortcut({
        ctrlKey: event.ctrlKey,
        shiftKey: event.shiftKey,
        altKey: event.altKey,
        metaKey: event.metaKey,
        key: event.key,
        dockOpen: open,
        targetTagName: el?.tagName ?? null,
        targetIsContentEditable: Boolean(el?.isContentEditable),
        targetIsXtermTextarea: Boolean(el?.classList?.contains("xterm-helper-textarea")),
      });
      if (!matched) return;
      event.preventDefault();
      event.stopPropagation();
      setFull((prev) => !prev);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [open]);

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
    agentTabs,
    agentTab,
    agentSub,
    selectAgentSub: setAgentSub,
    openAgent,
    closeAgent,
    selectAgentTab,
    selectSessionTab,
    focusRemoteSession,
    hideDock,
    showDock,
    closeDock,
  };
}
