/**
 * 远程目标与凭据的 Tauri 桥（M1）。
 *
 * 只用 `commands.ts` 的 `call`，页面里禁止 fetch / XHR / WebSocket。
 * 返回形状与 Rust 侧 `master/src-tauri/src/commands/remote.rs` 一一对应；
 * 口令是单向写入的：前端只能提交，永远拿不回明文。
 */

import { CMD, call } from "./commands";

/** 远端协议；与 Rust 侧 `RemoteProtocol` 的持久化取值一致。 */
export type RemoteProtocol = "ssh" | "rdp";

/** 一条远程目标（已落库的快照）。 */
export interface RemoteTarget {
  /** 自增主键。 */
  id: number;
  /** 走 SSH 还是 RDP。 */
  protocol: RemoteProtocol;
  /** 目标主机（域名或 IP 原文）。 */
  host: string;
  /** 目标端口。 */
  port: number;
  /** 登录用户名；可能为空串。 */
  username: string;
  /** 展示标题；可能为空串。 */
  title: string;
  /** 保险箱引用；null 表示尚未保存口令。 */
  credentialRef: string | null;
  /** 创建时刻（Unix 毫秒）。 */
  createdAtMs: number;
  /** 最近修改时刻（Unix 毫秒）。 */
  updatedAtMs: number;
  /** 最近使用时刻（Unix 毫秒）；null 表示从未用过。 */
  lastUsedAtMs: number | null;
}

/** 新建 / 更新目标时的输入；不含 id 与时间戳。 */
export interface RemoteTargetDraft {
  /** 走 SSH 还是 RDP。 */
  protocol: RemoteProtocol;
  /** 目标主机。 */
  host: string;
  /** 目标端口。 */
  port: number;
  /** 登录用户名。 */
  username: string;
  /** 展示标题。 */
  title: string;
}

/** 单条远程目标的 TCP 端口延迟探测结果。 */
export interface TargetPingResult {
  /** 远程目标主键。 */
  targetId: number;
  /** TCP 握手耗时（毫秒）；超时或不可达为 null。 */
  rttMs: number | null;
  /** 端口是否可达。 */
  reachable: boolean;
}

/** 远程目标与凭据的全部入口。 */
export const remoteApi = {
  /** 列出全部目标（最近使用优先，从未用过的沉底）。 */
  list: (): Promise<RemoteTarget[]> => call<RemoteTarget[]>(CMD.remoteListTargets),
  /** 并发探测所有已保存目标的 TCP 延迟。 */
  pingTargets: (): Promise<TargetPingResult[]> => call<TargetPingResult[]>(CMD.remotePingTargets),
  /** 新建目标；传了 secret 就同时写入保险箱。返回新 id。 */
  create: (draft: RemoteTargetDraft, secret?: string): Promise<number> =>
    call<number>(CMD.remoteCreateTarget, { draft, secret }),
  /** 覆盖目标的可编辑字段；不动口令与最近使用时间。 */
  update: (id: number, draft: RemoteTargetDraft): Promise<void> =>
    call<void>(CMD.remoteUpdateTarget, { id, draft }),
  /** 删除目标并连带删除其口令。 */
  remove: (id: number): Promise<void> => call<void>(CMD.remoteDeleteTarget, { id }),
  /** 保存 / 替换某个目标的口令；旧口令会被同一次调用清掉。 */
  saveCredential: (id: number, secret: string): Promise<void> =>
    call<void>(CMD.remoteSaveCredential, { id, secret }),
  /** 查询某个目标是否已存有可用口令。 */
  hasCredential: (id: number): Promise<boolean> => call<boolean>(CMD.remoteHasCredential, { id }),

  // ---- 会话生命周期（M2 起；SSH 与 RDP 共用） ----

  /** 按已存目标建会话；返回进程内自增 sessionId。 */
  open: (targetId: number): Promise<number> => call<number>(CMD.remoteOpen, { targetId }),
  /** 主动断开；幂等，已断开的会话再调不报错。 */
  close: (sessionId: number): Promise<void> => call<void>(CMD.remoteClose, { sessionId }),
  /** 取全部会话快照；UI 每秒轮询一次，不要更高频。 */
  status: (): Promise<RemoteSessionInfo[]> => call<RemoteSessionInfo[]>(CMD.remoteStatus),

  // ---- SSH 终端（M3 / WP-1.1：输出改走 Tauri Channel 原始字节推送，输入直传 UTF-8） ----

  /** 写终端输入；直接发送 UTF-8 原文，不经过 Base64 编解码。 */
  sshWriteUtf8: (sessionId: number, data: string): Promise<void> =>
    call<void>(CMD.remoteSshWriteUtf8, { sessionId, data }),
  /** 改 PTY 尺寸；行列由 xterm fit 插件按字符格算好。 */
  sshResize: (sessionId: number, rows: number, cols: number): Promise<void> =>
    call<void>(CMD.remoteSshResize, { sessionId, rows, cols }),

  // ---- RDP 输入（M4 / M5；画面/音频/剪贴板/光标全走 Tauri 2 Channel 推流） ----

  /** 批量提交键鼠事件；core 按到达顺序串行写入会话，人工与 AI 共用。 */
  rdpInput: (sessionId: number, events: RdpInputEvent[]): Promise<void> =>
    call<void>(CMD.remoteRdpInput, { sessionId, events }),
};

/** 远程目标展示标题：优先用户备注，否则退回「用户@主机」或主机原文。 */
export function targetDisplayTitle(target: RemoteTarget): string {
  const title = target.title.trim();
  if (title !== "") return title;
  return target.username !== "" ? `${target.username}@${target.host}` : target.host;
}

/** 两位补零：日期展示固定宽度，避免列表里冒号上下跳动。 */
function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/** 把最近使用时间格式化成「mm-dd hh:mm」；null 表示从未使用。 */
export function formatLastUsedLabel(ms: number | null): string | null {
  if (ms === null) return null;
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return null;
  return `${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
}
/** 会话状态机的四个取值；与 Rust 侧 `SessionState` 序列化名一致。 */
export type RemoteSessionState = "connecting" | "ready" | "closed" | "failed";

/** 一条远程会话的只读快照。 */
export interface RemoteSessionInfo {
  /** 进程内自增标识。 */
  sessionId: number;
  /** 走 SSH 还是 RDP。 */
  protocol: RemoteProtocol;
  /** 目标主机原文。 */
  host: string;
  /** 目标端口。 */
  port: number;
  /** 展示标题。 */
  title: string;
  /** 当前状态。 */
  state: RemoteSessionState;
  /** 建会话时刻（Unix 毫秒）。 */
  startedAtMs: number;
}

/**
 * RDP 键鼠事件；与 Rust 侧 `core/src/remote/input.rs` 的 serde 定义一一对应。
 *
 * 坐标是「远端桌面像素坐标」（已经由画布把 CSS 尺寸换算回原生宽高），
 * 不是屏幕坐标，也不是 CSS 像素。
 */
export type RdpInputEvent =
  | { kind: "mouseMove"; x: number; y: number }
  | {
      kind: "mouseButton";
      /** 按键；中键为滚轮按下。 */
      button: "left" | "right" | "middle";
      /** true = 按下，false = 抬起。 */
      pressed: boolean;
      x: number;
      y: number;
    }
  | { kind: "wheel"; x: number; y: number; deltaY: number }
  | {
      kind: "key";
      /** `KeyboardEvent.code` 原值（如 "KeyA" / "ArrowLeft" / "ShiftLeft"）。 */
      code: string;
      pressed: boolean;
    }
  | { kind: "text"; text: string };
