// 右键菜单项：把「行类型 + 能力」映射成菜单条目，页面只负责渲染与分发。

export type RowMenuKind = "agent" | "ssh" | "rdp";

/** 行能力：由页面从会话 / 远程目标推导后传入。 */
export interface RowMenuAbility {
  /** 会话是否在线（远程目标恒为 true） */
  active: boolean;
  /** 是否允许卸载（仅 Agent 行有意义） */
  canUninstall: boolean;
  /** 不可卸载原因，禁用项的 title 文案 */
  uninstallReason?: string | null;
  /** 是否支持自启 / 持久化管理（Specter / Phantom 在线时可用） */
  canPersist?: boolean;
  /** 不可配置持久化时的禁用原因 */
  persistReason?: string | null;
}

export type RowMenuActionId =
  | "detail"
  | "terminal"
  | "screen"
  | "files"
  | "process"
  | "persist"
  | "connect"
  | "edit"
  | "delete"
  | "kill"
  | "uninstall";

export interface RowMenuItem {
  id: RowMenuActionId;
  label: string;
  enabled: boolean;
  /** 禁用原因，渲染成 title */
  reason?: string;
  /** 该项之前画一条分隔线 */
  separator?: boolean;
}

/** 会话休眠时文件 / 进程管理的统一禁用文案。 */
const SLEEPING_REASON = "会话休眠中，等待下次回连后再操作";

/** 卸载项在调用方未给出原因时的兜底文案。 */
const DEFAULT_UNINSTALL_REASON = "当前会话不可卸载";

/** SSH 行没有桌面通道时的禁用文案。 */
const SSH_NO_DESKTOP_REASON = "SSH 无桌面会话";

/** SSH 行没有进程列表时的禁用文案。 */
const SSH_NO_PROCESS_REASON = "SSH 无进程列表";

/** RDP 行没有终端通道时的禁用文案。 */
const RDP_NO_TERMINAL_REASON = "RDP 无终端通道";

/** RDP 行未开启驱动器重定向时的禁用文案。 */
const RDP_NO_FILE_REASON = "RDP 未接驱动器重定向";

/** RDP 行没有进程列表时的禁用文案。 */
const RDP_NO_PROCESS_REASON = "RDP 无进程列表";

/** Agent 行菜单：会话在线才放开文件 / 进程，持久化与卸载单独由能力位决定。 */
function agentMenu(ability: RowMenuAbility): RowMenuItem[] {
  const sleeping = !ability.active;
  const canPersist = ability.canPersist ?? ability.active;
  const persistReason = ability.persistReason ?? (sleeping ? SLEEPING_REASON : "当前会话不支持自启持久化");
  return [
    // 详情置顶：左键只做选中，主机信息统一从右键菜单打开浮动面板。
    { id: "detail", label: "主机详情", enabled: true },
    { id: "terminal", label: "终端管理", enabled: true },
    { id: "screen", label: "桌面管理", enabled: true },
    {
      id: "files",
      label: "文件管理",
      enabled: ability.active,
      ...(sleeping ? { reason: SLEEPING_REASON } : {}),
    },
    {
      id: "process",
      label: "进程管理",
      enabled: ability.active,
      ...(sleeping ? { reason: SLEEPING_REASON } : {}),
    },
    {
      id: "persist",
      label: "自启 / 持久化",
      enabled: canPersist,
      ...(canPersist ? {} : { reason: persistReason }),
    },
    { id: "kill", label: "结束会话", enabled: true, separator: true },
    {
      id: "uninstall",
      label: "卸载 Agent",
      enabled: ability.canUninstall,
      ...(ability.canUninstall ? {} : { reason: ability.uninstallReason ?? DEFAULT_UNINSTALL_REASON }),
      separator: false,
    },
  ];
}

/** SSH 行菜单：无桌面、无进程列表，其余能力恒开。 */
function sshMenu(): RowMenuItem[] {
  return [
    { id: "detail", label: "主机详情", enabled: true },
    { id: "connect", label: "连接", enabled: true },
    { id: "edit", label: "编辑", enabled: true },
    { id: "delete", label: "删除", enabled: true },
    { id: "terminal", label: "终端管理", enabled: true, separator: true },
    { id: "screen", label: "桌面管理", enabled: false, reason: SSH_NO_DESKTOP_REASON },
    { id: "files", label: "文件管理", enabled: true },
    { id: "process", label: "进程管理", enabled: false, reason: SSH_NO_PROCESS_REASON },
  ];
}

/** RDP 行菜单：只有桌面通道可用，终端 / 文件 / 进程均按未接线禁用。 */
function rdpMenu(): RowMenuItem[] {
  return [
    { id: "detail", label: "主机详情", enabled: true },
    { id: "connect", label: "连接", enabled: true },
    { id: "edit", label: "编辑", enabled: true },
    { id: "delete", label: "删除", enabled: true },
    { id: "screen", label: "桌面管理", enabled: true, separator: true },
    { id: "terminal", label: "终端管理", enabled: false, reason: RDP_NO_TERMINAL_REASON },
    { id: "files", label: "文件管理", enabled: false, reason: RDP_NO_FILE_REASON },
    { id: "process", label: "进程管理", enabled: false, reason: RDP_NO_PROCESS_REASON },
  ];
}

export function rowMenuItems(kind: RowMenuKind, ability: RowMenuAbility): RowMenuItem[] {
  switch (kind) {
    case "agent":
      return agentMenu(ability);
    case "ssh":
      return sshMenu();
    case "rdp":
      return rdpMenu();
    default: {
      // 穷尽检查：新增行类型时必须在这里补分支，否则编译报错。
      const unexpected: never = kind;
      return unexpected;
    }
  }
}
