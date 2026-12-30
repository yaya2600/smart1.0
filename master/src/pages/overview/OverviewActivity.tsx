// 会话表格上方的浮动活动窗口：右键菜单选「主机详情」后展示该行主机信息。
//
// 可见性不落盘：每次启动都从关闭态开始，避免用户还没操作就先弹出一块空面板；
// 只有高度落 localStorage，重开应用保持上次拖出来的高度。
import { useCallback, useEffect, useRef, useState } from "react";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget } from "../../lib/remoteApi";
import { canUninstallSession } from "../../lib/uninstallAgent";
import { canManageAgentPersistence } from "../../lib/persistenceAgent";
import { ActivityPanel, type ActivityAction, type ActivityView } from "./ActivityPanel";

/** localStorage 键：只持久化高度。 */
const HEIGHT_STORAGE_KEY = "smartlink.overview.activityHeight";
/** 默认高度（像素）：与手绘稿的 200 px 接近，又不至于盖住表格两行。 */
const DEFAULT_HEIGHT = 220;
/** 允许的高度区间：与 ActivityPanel 内部 clamp 保持一致，越界值读出来先收敛。 */
const MIN_HEIGHT = 160;
/** 上限与 ActivityPanel 一致，防止把整块表格盖住。 */
const MAX_HEIGHT = 420;

/** 读高度偏好；不存在或解析失败时用兜底值。 */
function readHeight(): number {
  try {
    const raw = window.localStorage.getItem(HEIGHT_STORAGE_KEY);
    if (raw === null) return DEFAULT_HEIGHT;
    const parsed = Number.parseInt(raw, 10);
    if (!Number.isFinite(parsed)) return DEFAULT_HEIGHT;
    return Math.min(MAX_HEIGHT, Math.max(MIN_HEIGHT, parsed));
  } catch {
    // 隐私模式 / 存储被禁用时 localStorage 会抛异常，直接回到默认值。
    return DEFAULT_HEIGHT;
  }
}

/** 写高度偏好；写失败不影响界面。 */
function writePref(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // 存储不可用时只丢记忆能力，拖高当次仍然生效。
  }
}

export interface OverviewActivityProps {
  /** 是否可见；false 时整个组件不渲染，不挤占表格高度 */
  visible: boolean;
  /** 关闭浮动窗口 */
  onClose: () => void;
  /** 当前选中的 Agent 会话（按表格顺序，可能有多个） */
  pickedRows: SessionRecord[];
  /** 命中筛选的远程目标 */
  targets: RemoteTarget[];
  /** 批量选区键集合，远程目标键为 remote-<id> */
  selected: ReadonlySet<string>;
  /** 当前高亮的会话 id；优先展示这一行，其次退回选区第一行 */
  selectedId: string | null;
  /** 右键「主机详情」点中的远程目标 id；有值时优先展示它 */
  detailTargetId?: number | null;
  /** 最近一次成功连接的目标 id；用来说明远程目标是否已有会话 */
  connectedTargetId: number | null;
  /** 远程目标「编辑」 */
  onEditRemote: (target: RemoteTarget) => void;
  /** 远程目标「删除」 */
  onDeleteRemote: (target: RemoteTarget) => void;
  /** Agent 会话「自启 / 持久化管理」 */
  onPersist?: (row: SessionRecord) => void;
  /** Agent 会话「结束会话」 */
  onKill: (row: SessionRecord) => void;
  /** Agent 会话「卸载」 */
  onUninstall: (row: SessionRecord) => void;
}

/** 选区里第一个远程目标；没有则返回 null。 */
function firstSelectedTarget(targets: RemoteTarget[], selected: ReadonlySet<string>): RemoteTarget | null {
  return targets.find((target) => selected.has(`remote-${target.id}`)) ?? null;
}

export function OverviewActivity({
  visible,
  onClose,
  pickedRows,
  targets,
  selected,
  selectedId,
  detailTargetId,
  connectedTargetId,
  onEditRemote,
  onDeleteRemote,
  onPersist,
  onKill,
  onUninstall,
}: OverviewActivityProps) {
  const [height, setHeight] = useState<number>(readHeight);
  const mountedRef = useRef(false);

  // 保存只在用户拖动改动后触发，首次挂载绝不重写 localStorage（W18）。
  useEffect(() => {
    if (!mountedRef.current) {
      mountedRef.current = true;
      return;
    }
    writePref(HEIGHT_STORAGE_KEY, String(height));
  }, [height]);

  // 优先级：右键点名的远程目标 → 当前高亮 Agent 行 → 选区第一个远程目标；都没有就显示占位。
  // 点名目标必须压过 Agent 高亮，否则右键远程目标的「主机详情」永远显示不出来。
  const pinnedTarget =
    detailTargetId !== undefined && detailTargetId !== null
      ? (targets.find((item) => item.id === detailTargetId) ?? null)
      : null;
  const agent = pickedRows.find((row) => row.id === selectedId) ?? pickedRows[0] ?? null;
  const target = pinnedTarget ?? (agent === null ? firstSelectedTarget(targets, selected) : null);
  const view: ActivityView =
    pinnedTarget !== null
      ? { kind: "remote", target: pinnedTarget, connected: pinnedTarget.id === connectedTargetId }
      : agent !== null
        ? { kind: "agent", row: agent }
        : target !== null
          ? { kind: "remote", target, connected: target.id === connectedTargetId }
          : null;

  // Agent 动作：休眠会话仍可结束；持久化与卸载只对能力表允许的家族出现。
  const actions: ActivityAction[] =
    view === null
      ? []
      : view.kind === "agent"
        ? [
            ...(onPersist && canManageAgentPersistence(view.row)
              ? [{ id: "persist", label: "自启管理" }]
              : []),
            { id: "kill", label: "结束会话", tone: "danger" },
            ...(canUninstallSession(view.row)
              ? [{ id: "uninstall", label: "卸载 Agent", tone: "danger" as const }]
              : []),
          ]
        : [
            { id: "edit", label: "编辑" },
            { id: "delete", label: "删除", tone: "danger" },
          ];

  const handleAction = useCallback(
    (id: string) => {
      if (view === null) return;
      if (view.kind === "agent") {
        if (id === "persist" && onPersist) onPersist(view.row);
        if (id === "kill") onKill(view.row);
        if (id === "uninstall") onUninstall(view.row);
        return;
      }
      if (id === "edit") onEditRemote(view.target);
      if (id === "delete") onDeleteRemote(view.target);
    },
    [onDeleteRemote, onEditRemote, onKill, onPersist, onUninstall, view],
  );

  // 所有 hook 都已经执行完，才可以按可见性直接卸载 DOM；关闭即彻底消失。
  if (!visible) return null;

  return (
    <div className="absolute left-0 right-0 bottom-9 z-[4] px-3 pointer-events-none">
      <ActivityPanel
        view={view}
        actions={actions}
        onAction={handleAction}
        onClose={onClose}
        height={height}
        onHeightChange={setHeight}
      />
    </div>
  );
}
