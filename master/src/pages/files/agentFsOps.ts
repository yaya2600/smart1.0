//! Agent 远端文件系统变更与读取操作（CommandFs = 15）。
//!
//! 覆盖右键菜单需要的高频动作：新建目录（mkdir）、删除（remove）、重命名（move）、
//! 查看文本内容（cat）。全部走 Tauri `agent_task` + `agent:event` 事件流，零 Base64、零轮询。

import { agentTask } from "../../lib/commands.ts";
import {
  TRANSFER_TIMEOUT_MS,
  TransferTimeoutError,
  extractEventEntries,
  type TransferEventSource,
} from "../../lib/fileTransfer.ts";
import { agentEventSource, extractTaskId } from "./transferTransport.ts";

/** DemonCommand::CommandFs（0x0F）的十进制字符串形式。 */
const COMMAND_FS_ID = "15";

/** 等待单次文件系统回执时的休眠切片，单位毫秒。 */
const FS_WAIT_SLICE_MS = 50;

/** 文本查看默认超时，单位毫秒（复用传输超时下限，30 秒足够常规文本读取）。 */
const FS_OP_TIMEOUT_MS = Math.min(TRANSFER_TIMEOUT_MS, 30_000);

/** 单次文件系统回执结果。 */
export interface AgentFsOpResult {
  /** 服务端汇总文案（如 `Created directory: ...`）。 */
  message: string;
  /** 可选正文负载（如 `cat` 返回的文件文本）。 */
  output: string;
}

/** 规范化 DemonID：协议字段统一 8 位大写十六进制。 */
function demonId(agentId: string): string {
  return agentId.toUpperCase();
}

/** 校验新名称（新建目录 / 重命名）不能包含路径分隔符或相对段。 */
export function validateSingleEntryName(rawName: string): string {
  const name = rawName.trim();
  if (!name) throw new Error("名称不能为空");
  if (name === "." || name === "..") throw new Error("名称不能为 . 或 ..");
  if (name.includes("/") || name.includes("\\")) {
    throw new Error("名称不能包含路径分隔符（/ 或 \\）");
  }
  return name;
}

/** 把 Agent 目录表里的大小字符串（如 `1,234` / `4096`）解析成数字，便于排序。 */
export function parseRemoteSize(sizeText: string): number {
  const cleaned = sizeText.replace(/,/g, "").trim();
  if (!cleaned || cleaned === "-" || cleaned === "—") return 0;
  const parsed = Number.parseInt(cleaned, 10);
  return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * 把 Agent 目录表里的修改时间（`MM/DD/YYYY HH:mm`）解析为时间戳，便于排序。
 * 无法识别时回落 0，保持排序稳定不抛错。
 */
export function parseRemoteModifiedMs(modifiedText: string): number {
  const match = /^(\d{2})\/(\d{2})\/(\d{4})\s+(\d{2}):(\d{2})$/.exec(modifiedText.trim());
  if (!match) return 0;
  const month = Number.parseInt(match[1], 10);
  const day = Number.parseInt(match[2], 10);
  const year = Number.parseInt(match[3], 10);
  const hour = Number.parseInt(match[4], 10);
  const minute = Number.parseInt(match[5], 10);
  const ts = Date.UTC(year, month - 1, day, hour, minute);
  return Number.isFinite(ts) ? ts : 0;
}

/** 订阅 `agent:event` 等待指定任务的首条结果回执（Error 抛错，其余视为完成）。 */
export async function awaitAgentFsResult(
  source: TransferEventSource,
  taskId: string,
  timeoutMs: number = FS_OP_TIMEOUT_MS,
): Promise<AgentFsOpResult> {
  const deadline = Date.now() + timeoutMs;
  let finished = false;
  let failure: Error | null = null;
  let result: AgentFsOpResult = { message: "", output: "" };

  const handle = (payload: unknown): void => {
    if (finished) return;
    for (const entry of extractEventEntries(payload)) {
      if ((entry.task_id ?? "") !== taskId) continue;
      const type = (entry.response_type ?? "").toUpperCase();
      const message = (entry.message ?? "").trim();
      const output = entry.output ?? "";
      if (type.includes("ERROR")) {
        failure = new Error(message || output.trim() || "Agent 返回文件操作错误");
        finished = true;
        return;
      }
      result = { message, output };
      finished = true;
      return;
    }
  };

  const subscribed = source.subscribe(handle);
  let unsubscribe: (() => void) | null = null;
  try {
    unsubscribe = typeof subscribed === "function" ? subscribed : await subscribed;
    while (!finished) {
      if (Date.now() >= deadline) throw new TransferTimeoutError(timeoutMs);
      await new Promise((resolve) => setTimeout(resolve, FS_WAIT_SLICE_MS));
    }
  } finally {
    unsubscribe?.();
  }

  if (failure !== null) throw failure;
  return result;
}

/** 下发一条 `CommandFs` 任务并等待结果回执。 */
async function runFsTask(body: Record<string, unknown>): Promise<AgentFsOpResult> {
  const response = await agentTask<unknown>(body);
  const taskId = extractTaskId(response);
  if (taskId === null) {
    throw new Error("文件操作命令没有返回任务 id，无法等待回执");
  }
  return awaitAgentFsResult(agentEventSource, taskId);
}

/** 在远端创建目录（`CommandFs mkdir`）。 */
export async function agentFsMkdir(agentId: string, dirPath: string): Promise<AgentFsOpResult> {
  return runFsTask({
    TaskID: "",
    CommandID: COMMAND_FS_ID,
    CommandLine: `mkdir ${dirPath}`,
    DemonID: demonId(agentId),
    SubCommand: "mkdir",
    Arguments: dirPath,
  });
}

/** 删除远端文件或目录（`CommandFs remove`）。 */
export async function agentFsRemove(agentId: string, targetPath: string): Promise<AgentFsOpResult> {
  return runFsTask({
    TaskID: "",
    CommandID: COMMAND_FS_ID,
    CommandLine: `rm ${targetPath}`,
    DemonID: demonId(agentId),
    SubCommand: "remove",
    Arguments: targetPath,
  });
}

/** 重命名或移动远端路径（`CommandFs move`，明文 `From` / `To`，零 Base64）。 */
export async function agentFsMove(
  agentId: string,
  fromPath: string,
  toPath: string,
): Promise<AgentFsOpResult> {
  return runFsTask({
    TaskID: "",
    CommandID: COMMAND_FS_ID,
    CommandLine: `mv ${fromPath} ${toPath}`,
    DemonID: demonId(agentId),
    SubCommand: "move",
    From: fromPath,
    To: toPath,
  });
}

/** 读取远端文件内容（`CommandFs cat`，明文 `Path`，零 Base64）。 */
export async function agentFsCat(agentId: string, filePath: string): Promise<AgentFsOpResult> {
  return runFsTask({
    TaskID: "",
    CommandID: COMMAND_FS_ID,
    CommandLine: `cat ${filePath}`,
    DemonID: demonId(agentId),
    SubCommand: "cat",
    Path: filePath,
  });
}
