/**
 * SSH 断线一键重连纯逻辑与回滚暂存（WP-3.2）。
 *
 * 1. 按会话的协议 / 主机 / 端口（优先匹配展示标题）回查已保存的 `RemoteTarget`；
 * 2. 点击「重新连接」前暂存旧终端回滚文本，新会话挂载时自动回放并插入分隔提示，
 *    让用户在重连后仍可查阅断线前的命令输出。
 */
import type { RemoteSessionInfo, RemoteTarget } from "./remoteApi.ts";

/** 计算远程目标展示名（纯逻辑副本，避免把运行时 Tauri 命令桥拖进单测模块）。 */
function displayLabel(target: Pick<RemoteTarget, "title" | "username" | "host">): string {
  const title = target.title.trim();
  if (title !== "") return title;
  return target.username !== "" ? `${target.username}@${target.host}` : target.host;
}

/** 单条暂存回滚最大字符数（256K 字符足够保留数千行终端输出且防止内存膨胀）。 */
const MAX_CARRYOVER_CHARS = 256 * 1024;
/** 内存中最多保留的待重连主机槽位数。 */
const MAX_CARRYOVER_KEYS = 16;

const scrollbackCarryover = new Map<string, string>();

/** 生成主机的重连暂存键（忽略主机名大小写）。 */
export function sshReconnectKey(host: string, port: number): string {
  return `${host.trim().toLowerCase()}:${port}`;
}

/**
 * 为已断开的远程会话匹配目标簿中对应的 `RemoteTarget`。
 *
 * 同主机同端口可能存在多个账号目标（例如 root 与 deploy）：优先匹配标题一致项，
 * 找不到完全一致项时回落到第一条同协议/同主机/同端口目标。
 */
export function findReconnectTarget(
  session: Pick<RemoteSessionInfo, "protocol" | "host" | "port" | "title">,
  targets: readonly RemoteTarget[],
): RemoteTarget | null {
  const hostLower = session.host.trim().toLowerCase();
  const candidates = targets.filter(
    (target) =>
      target.protocol === session.protocol &&
      target.host.trim().toLowerCase() === hostLower &&
      target.port === session.port,
  );
  if (candidates.length === 0) return null;
  if (candidates.length === 1) return candidates[0];
  const sessionTitle = session.title.trim();
  if (sessionTitle.length > 0) {
    const exact = candidates.find(
      (target) => target.title.trim() === sessionTitle || displayLabel(target) === sessionTitle,
    );
    if (exact) return exact;
  }
  return candidates[0];
}

/** 构造重连后的回滚前置文本（去掉末尾空行并追加暗色重连分隔线）。 */
export function buildReconnectCarryover(lines: readonly string[]): string {
  let end = lines.length;
  while (end > 0 && lines[end - 1].trim().length === 0) {
    end -= 1;
  }
  if (end === 0) return "";
  let joined = lines.slice(0, end).join("\r\n");
  if (joined.length > MAX_CARRYOVER_CHARS) {
    joined = joined.slice(joined.length - MAX_CARRYOVER_CHARS);
  }
  return `${joined}\r\n\x1b[90m─── 已重新连接 ───\x1b[0m\r\n`;
}

/** 暂存指定主机的旧终端回滚，供新会话挂载时一次性消费。 */
export function stashSshScrollback(endpointKey: string, text: string): void {
  if (!endpointKey || text.length === 0) return;
  if (scrollbackCarryover.has(endpointKey)) {
    scrollbackCarryover.delete(endpointKey);
  } else if (scrollbackCarryover.size >= MAX_CARRYOVER_KEYS) {
    const oldest = scrollbackCarryover.keys().next().value;
    if (oldest !== undefined) scrollbackCarryover.delete(oldest);
  }
  scrollbackCarryover.set(endpointKey, text);
}

/** 取出并清空指定主机的回滚暂存；无暂存返回 null。 */
export function takeSshScrollback(endpointKey: string): string | null {
  if (!endpointKey) return null;
  const text = scrollbackCarryover.get(endpointKey) ?? null;
  if (text !== null) scrollbackCarryover.delete(endpointKey);
  return text;
}
