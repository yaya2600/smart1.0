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

/** 一级标签显示名：优先用目标标题，没有标题时退回 host:port。 */
export function sessionLabel(session: RemoteSessionInfo): string {
  return session.title.trim() !== "" ? session.title : `${session.host}:${session.port}`;
}
