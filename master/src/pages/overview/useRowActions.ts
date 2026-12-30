// 会话表格右键菜单 + 「结束会话 / 卸载」两个确认弹窗的状态机。
// 页面只声明「某个菜单项被点了要做什么」，定位、补选行、分发、弹窗与请求状态都在这里。
import { useCallback, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget } from "../../lib/remoteApi";
import { describeAgentTaskError, killAgent } from "../../lib/sessionActions";
import {
  canUninstallSession,
  uninstallSession,
  uninstallUnavailableReason,
  type UninstallMode,
} from "../../lib/uninstallAgent";
import { canManageAgentPersistence } from "../../lib/persistenceAgent";
import { rowMenuItems, type RowMenuActionId, type RowMenuItem } from "../../lib/rowMenuItems";
import type { BatchSelection } from "../../lib/useBatchSelection";
import type { ShowToast } from "./useRemoteTargetActions";
import type { SubTabId } from "../../lib/workbenchTabs";

/** 右键菜单的上下文：坐标 + 命中的那一行（Agent 或远程目标二选一）。 */
export interface RowMenuState {
  /** 行类型决定菜单项集合 */
  kind: "agent" | "ssh" | "rdp";
  /** 视口坐标（clientX / clientY），portal 到 body 后直接使用 */
  x: number;
  y: number;
  /** Agent 会话行 */
  row?: SessionRecord;
  /** 远程目标行 */
  target?: RemoteTarget;
}

/** 菜单项被选中后页面要执行的动作；连接类动作带落点页签。 */
export interface RowActionHandlers {
  /** 打开 Agent 行的浮动主机详情（左键只选中，详情只从这里来） */
  onShowDetail: (row: SessionRecord) => void;
  /** 打开远程目标行的浮动主机详情 */
  onShowRemoteDetail: (target: RemoteTarget) => void;
  /** Agent 四项管理动作统一落到会话坞工作台：sub 决定二级标签 */
  onOpenAgent: (row: SessionRecord, sub: SubTabId) => void;
  /** 远程目标连接：tab 决定落到终端还是 SFTP */
  onConnect: (target: RemoteTarget, tab: "terminal" | "sftp") => void;
  /** 远程目标编辑 */
  onEdit: (target: RemoteTarget) => void;
  /** 远程目标删除 */
  onDelete: (target: RemoteTarget) => void;
}

/** hook 入参。 */
export interface UseRowActionsArgs {
  /** 批量选区：右键时把该行切成唯一选中，与 Windows 行为一致 */
  selection: BatchSelection;
  showToast: ShowToast;
  /** 结束 / 卸载成功后刷新会话列表 */
  refresh: () => void;
  handlers: RowActionHandlers;
}

export interface RowActions {
  /** 当前打开菜单；null 表示关闭 */
  menu: RowMenuState | null;
  /** 当前菜单要渲染的条目 */
  items: RowMenuItem[];
  /** Agent 行右键入口（事件已完成 preventDefault） */
  openAgent: (row: SessionRecord, event: ReactMouseEvent) => void;
  /** 远程目标行右键入口 */
  openRemote: (target: RemoteTarget, event: ReactMouseEvent) => void;
  /** 关闭菜单（Esc / 点外部 / 选中后） */
  close: () => void;
  /** 选中某项 */
  select: (id: RowMenuActionId) => void;
  /** 结束会话确认弹窗 */
  killTarget: SessionRecord | null;
  setKillTarget: (row: SessionRecord | null) => void;
  /** 卸载确认弹窗 */
  uninstallTarget: SessionRecord | null;
  setUninstallTarget: (row: SessionRecord | null) => void;
  /** 持久化管理弹窗 */
  persistTarget: SessionRecord | null;
  setPersistTarget: (row: SessionRecord | null) => void;
  /** 两个弹窗的请求中标志（防连点） */
  killing: boolean;
  uninstalling: boolean;
  /** 确认结束会话 */
  confirmKill: (force: boolean) => Promise<void>;
  /** 确认卸载 */
  confirmUninstall: (mode: UninstallMode) => Promise<void>;
}

export function useRowActions({ selection, showToast, refresh, handlers }: UseRowActionsArgs): RowActions {
  const [menu, setMenu] = useState<RowMenuState | null>(null);
  const [killTarget, setKillTarget] = useState<SessionRecord | null>(null);
  const [uninstallTarget, setUninstallTarget] = useState<SessionRecord | null>(null);
  const [persistTarget, setPersistTarget] = useState<SessionRecord | null>(null);
  const [killing, setKilling] = useState(false);
  const [uninstalling, setUninstalling] = useState(false);

  const close = useCallback(() => setMenu(null), []);

  // 右键先补选：把整行选成唯一选中项，活动窗口立刻跟着切到这台主机。
  const openMenu = (state: Omit<RowMenuState, "x" | "y">, key: string, event: ReactMouseEvent) => {
    event.preventDefault();
    selection.clear();
    selection.toggleRow(key, false, false);
    setMenu({ ...state, x: event.clientX, y: event.clientY });
  };

  const openAgent = (row: SessionRecord, event: ReactMouseEvent) =>
    openMenu({ kind: "agent", row }, row.id, event);

  const openRemote = (target: RemoteTarget, event: ReactMouseEvent) =>
    openMenu({ kind: target.protocol, target }, `remote-${target.id}`, event);

  // 能力位只对 Agent 行有意义；远程目标恒在线、永不卸载。
  const items: RowMenuItem[] =
    menu === null
      ? []
      : rowMenuItems(
          menu.kind,
          menu.kind === "agent" && menu.row !== undefined
            ? {
                active: menu.row.status === "active",
                canUninstall: canUninstallSession(menu.row),
                uninstallReason: uninstallUnavailableReason(menu.row),
                canPersist: canManageAgentPersistence(menu.row),
                persistReason:
                  menu.row.agent === "Archon"
                    ? "Archon 无内置自启持久化"
                    : menu.row.status !== "active"
                      ? "会话休眠中，等待下次回连后再操作"
                      : null,
              }
            : { active: true, canUninstall: false },
        );

  const select = (id: RowMenuActionId) => {
    const current = menu;
    setMenu(null);
    if (current === null) return;
    if (current.row !== undefined) {
      const row = current.row;
      switch (id) {
        case "detail":
          handlers.onShowDetail(row);
          return;
        case "terminal":
          handlers.onOpenAgent(row, "terminal");
          return;
        case "screen":
          handlers.onOpenAgent(row, "screen");
          return;
        case "files":
          handlers.onOpenAgent(row, "files");
          return;
        case "process":
          handlers.onOpenAgent(row, "process");
          return;
        case "persist":
          setPersistTarget(row);
          return;
        case "kill":
          setKillTarget(row);
          return;
        case "uninstall":
          setUninstallTarget(row);
          return;
        default:
          return;
      }
    }
    const target = current.target;
    if (target === undefined) return;
    switch (id) {
      case "detail":
        handlers.onShowRemoteDetail(target);
        return;
      case "connect":
      case "terminal":
        handlers.onConnect(target, "terminal");
        return;
      case "screen":
        handlers.onConnect(target, "terminal");
        return;
      case "files":
        handlers.onConnect(target, "sftp");
        return;
      case "edit":
        handlers.onEdit(target);
        return;
      case "delete":
        handlers.onDelete(target);
        return;
      default:
        return;
    }
  };

  const killingRef = useRef(false);
  const uninstallingRef = useRef(false);

  // 结束会话：优雅只下发退出命令，强制立即移除注册表；同步 ref 锁防双击重复下发（W18）。
  const confirmKill = async (force: boolean) => {
    const target = killTarget;
    if (target === null || killingRef.current) return;
    killingRef.current = true;
    setKilling(true);
    try {
      await killAgent(target.id, force);
      showToast(force ? "已强制结束会话" : "已下发结束命令，等待 Agent 退出", "success");
      setKillTarget(null);
      refresh();
    } catch (error) {
      showToast(`结束会话失败：${describeAgentTaskError(error)}`, "error");
    } finally {
      killingRef.current = false;
      setKilling(false);
    }
  };

  // 卸载：Specter / Phantom / Archon 统一按模式下发 3010；同步 ref 锁防双击（W18）。
  const confirmUninstall = async (mode: UninstallMode) => {
    const target = uninstallTarget;
    if (target === null || uninstallingRef.current) return;
    uninstallingRef.current = true;
    setUninstalling(true);
    try {
      await uninstallSession(target, mode);
      showToast(
        mode === "full"
          ? `已下发 ${target.agent} 完整卸载命令，Agent 将在回包后退出`
          : "已下发持久化清理命令，Agent 保持运行",
        "success",
      );
      setUninstallTarget(null);
      refresh();
    } catch (error) {
      showToast(`卸载失败：${describeAgentTaskError(error)}`, "error");
    } finally {
      uninstallingRef.current = false;
      setUninstalling(false);
    }
  };

  return {
    menu,
    items,
    openAgent,
    openRemote,
    close,
    select,
    killTarget,
    setKillTarget,
    uninstallTarget,
    setUninstallTarget,
    persistTarget,
    setPersistTarget,
    killing,
    uninstalling,
    confirmKill,
    confirmUninstall,
  };
}
