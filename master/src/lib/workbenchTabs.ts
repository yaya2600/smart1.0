// 工作台标签模型：一级标签 = 「会话列表」+ 每个已打开会话 / Agent；二级标签由协议决定。
// 纯函数放在 lib，是为了让 node --test 直接覆盖协议差异，组件层不再重复判断。
import type { RemoteProtocol, RemoteSessionInfo, RemoteSessionState } from "./remoteApi";

/** 工作台能承载的会话类型；agent 已并入工作台，与 SSH / RDP 共用一级标签条。 */
export type WorkbenchProtocol = RemoteProtocol | "agent";

/** 工作台一级标签里的 Agent：只需要 id 和主机名，不复制会话记录。 */
export interface AgentTab {
  /** Agent 8 位短 id，与 SessionRecord.id 同源 */
  id: string;
  /** 主机名，标签只显示主机名，与远程目标口径一致 */
  host: string;
}

/** 二级标签 id：跨协议统一取值，换协议时只取交集。 */
export type SubTabId = "terminal" | "screen" | "files" | "process";

/** 一个二级标签的定义；灰显项必须带原因，界面直接显示这句原因。 */
export interface SubTabDef {
  /** 标签 id */
  id: SubTabId;
  /** 标签文案 */
  label: string;
  /** 非空表示不可点，内容就是灰显原因 */
  disabledReason?: string;
}

/** Agent 四个管理页：终端 / 桌面 / 文件 / 进程。 */
const AGENT_SUBTABS: SubTabDef[] = [
  { id: "terminal", label: "终端管理" },
  { id: "screen", label: "桌面管理" },
  { id: "files", label: "文件管理" },
  { id: "process", label: "进程管理" },
];

/** SSH 只有终端与文件两页；桌面与进程不复用。 */
const SSH_SUBTABS: SubTabDef[] = [
  { id: "terminal", label: "终端管理" },
  { id: "files", label: "文件管理" },
];

/** RDP 画面占满，没有二级标签。 */
const RDP_SUBTABS: SubTabDef[] = [];

/**
 * 取某协议的二级标签。
 * @param protocol 会话协议
 */
export function subTabsFor(protocol: WorkbenchProtocol): SubTabDef[] {
  switch (protocol) {
    case "agent":
      return AGENT_SUBTABS;
    case "ssh":
      return SSH_SUBTABS;
    case "rdp":
      return RDP_SUBTABS;
  }
}

/**
 * 把当前二级标签夹到新协议支持的范围内。
 *
 * 为什么要夹：用户在 SSH 的「文件管理」上切到 RDP 时，files 不是 RDP 的合法标签，
 * 直接留着会渲染空白；协议没有二级标签（RDP）时返回 null，由界面走「画面占满」。
 *
 * @param protocol 新协议
 * @param wanted 当前标签；可以为 null
 */
export function clampSubTab(protocol: WorkbenchProtocol, wanted: SubTabId | null): SubTabId | null {
  const allowed = subTabsFor(protocol);
  if (allowed.length === 0) return null;
  if (wanted !== null && allowed.some((tab) => tab.id === wanted)) return wanted;
  return allowed[0].id;
}

/** 协议角标文案。 */
export function protocolLabel(protocol: WorkbenchProtocol): string {
  switch (protocol) {
    case "agent":
      return "AGENT";
    case "ssh":
      return "SSH";
    case "rdp":
      return "RDP";
  }
}

/** 会话状态中文文案；与后端 SessionState 的四个取值一一对应。 */
export const SESSION_STATE_TEXT: Record<RemoteSessionState, string> = {
  connecting: "连接中",
  ready: "就绪",
  closed: "已关闭",
  failed: "失败",
};

/** 一级标签显示名：只显示主机地址（IP / 主机名）；端口与状态放悬停提示，避免标签条高度错位。 */
export function sessionLabel(session: RemoteSessionInfo): string {
  return session.host;
}

/** 一级标签键前缀：会话 `s-<sessionId>`，Agent `a-<agentId>`。 */
export const SESSION_KEY_PREFIX = "s-";
export const AGENT_KEY_PREFIX = "a-";

/** 点击工作台一级标签解析结果：明确区分 Agent 与远程会话，避免点击远程会话时漏清 Agent 选中态。 */
export type WorkbenchTabTarget =
  | { kind: "agent"; id: string }
  | { kind: "session"; sessionId: number };

/** 解析一级标签键；未知格式返回 null。 */
export function parseWorkbenchTabKey(key: string): WorkbenchTabTarget | null {
  if (key.startsWith(AGENT_KEY_PREFIX)) {
    const id = key.slice(AGENT_KEY_PREFIX.length);
    return id.length > 0 ? { kind: "agent", id } : null;
  }
  if (key.startsWith(SESSION_KEY_PREFIX)) {
    const parsed = Number.parseInt(key.slice(SESSION_KEY_PREFIX.length), 10);
    return Number.isFinite(parsed) ? { kind: "session", sessionId: parsed } : null;
  }
  return null;
}

/**
 * 关闭一个 Agent 一级标签后，计算下一个应选中的 `agentTab`。
 *
 * 关键口径：最后一个 Agent 关闭时只返回 `null`、绝不直接关会话坞——
 * 若还有存活的 SSH/RDP 会话，工作台会自动切过去显示；真的零标签时再由
 * `shouldAutoCloseDock` 统一收起会话坞。
 */
export function resolveAgentTabAfterClose(
  agentTabs: readonly AgentTab[],
  currentAgentTab: string | null,
  closingId: string,
): string | null {
  if (currentAgentTab !== closingId) return currentAgentTab;
  const remaining = agentTabs.filter((item) => item.id !== closingId);
  return remaining.length > 0 ? remaining[remaining.length - 1].id : null;
}

/** 判断会话坞是否应自动收起的输入快照。 */
export interface AutoCloseDockInput {
  /** 会话坞当前是否打开可见；隐藏态不应重复触发收起 */
  active: boolean;
  /** 是否正在建立新连接 */
  connecting: boolean;
  /** 远程会话首份快照是否已同步回来 */
  synced: boolean;
  /** 当前一级标签总数（Agent + 远程会话） */
  tabCount: number;
  /** 是否有尚未消费或仍在等待快照落地的新建远程会话 id */
  pendingSessionId: number | null;
}

/** 仅当活跃、已同步、非建连、无待选会话且零标签时自动收起会话坞。 */
export function shouldAutoCloseDock(input: AutoCloseDockInput): boolean {
  return (
    input.active &&
    !input.connecting &&
    input.synced &&
    input.tabCount === 0 &&
    input.pendingSessionId === null
  );
}

/** 过滤远程会话快照：排除后端 `closed` 墓碑与前端已乐观关闭的会话（W13）。 */
export function filterVisibleRemoteSessions(
  snapshot: readonly RemoteSessionInfo[],
  dismissed: ReadonlySet<number>,
): RemoteSessionInfo[] {
  return snapshot.filter(
    (session) => session.state !== "closed" && !dismissed.has(session.sessionId),
  );
}

/** 回收已被后端彻底移出快照的已关闭 id，防止 `dismissed` 集合无限增长。 */
export function pruneDismissedSessionIds(
  dismissed: Set<number>,
  snapshot: readonly RemoteSessionInfo[],
): void {
  if (dismissed.size === 0) return;
  const present = new Set(snapshot.map((session) => session.sessionId));
  for (const id of dismissed) {
    if (!present.has(id)) dismissed.delete(id);
  }
}

/**
 * 远程会话选中态收敛（W11）。
 *
 * 当刚建好的新会话 `pendingSelectId` 尚未出现在本轮快照中时，绝不把 `selectedId`
 * 退回 `sessions[0]`，否则开第 2 个远程会话后会瞬间被拉回第 1 个页签；
 * 待快照包含 `pendingSelectId` 后锁定该页签并清空待选态。
 */
export function resolveSelectedSessionId(input: {
  sessions: readonly RemoteSessionInfo[];
  selectedId: number | null;
  pendingSelectId: number | null;
}): { selectedId: number | null; pendingSelectId: number | null } {
  const { sessions, selectedId, pendingSelectId } = input;
  if (pendingSelectId !== null) {
    if (sessions.some((session) => session.sessionId === pendingSelectId)) {
      return { selectedId: pendingSelectId, pendingSelectId: null };
    }
    return { selectedId: pendingSelectId, pendingSelectId };
  }
  if (sessions.length === 0) {
    return { selectedId: null, pendingSelectId: null };
  }
  if (selectedId !== null && sessions.some((session) => session.sessionId === selectedId)) {
    return { selectedId, pendingSelectId: null };
  }
  return { selectedId: sessions[0].sessionId, pendingSelectId: null };
}
