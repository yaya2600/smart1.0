//! agent 任务下发与输出轮询的桥接层（v2 单进程版）。
//!
//! 交互终端的取数模型是「下发一次 + 按游标增量拉取」：
//! Rust 侧把每条 agent 响应写进 SQLite，前端用 `since` 游标只捞新增行，
//! 因此不需要长连接，刷新页面也不会丢历史（游标归零即可全量重放）。
//!
//! v2 起不再有 REST / WebSocket：所有动作都收敛到 Tauri command
//! （`agent_task` / `agent_output` / `agent_kill` / `agent_show`）。
//! 网络动作统一收敛到 AgentGateway 接口：生产环境用直调 Tauri 的默认实现，
//! 单元测试则注入假 gateway（见 agentApi.test.ts），避免在 node 里触碰 invoke。

import type {
  AgentKillMode,
  AgentKillResult,
  AgentOutputPage,
  AgentShowRecord,
  AgentTaskQueued,
  AgentTaskRequest,
} from "./agentTypes.ts";
import {
  CLIPBOARD_OP_GET,
  CLIPBOARD_OP_SET,
  encodeClipboardRequest,
} from "./clipboardCodec.ts";
import { agentKill, agentOutput, agentSendRaw, agentShow, agentTask } from "./commands.ts";

/**
 * agent 操作的最小通道接口。
 *
 * 抽出它的目的：单元测试需要在不启动 Tauri、不启动 Rust 后端的前提下
 * 验证命令体组装与游标传递；业务代码也只依赖这个窄接口而非具体传输实现。
 */
export interface AgentGateway {
  /** 下发一条完整任务体，返回入队结果。 */
  task(agentId: string, body: AgentTaskRequest): Promise<AgentTaskQueued>;
  /** 下发一条原始二进制载荷命令（2590/2600/2610/3000/3010，零 Base64）。 */
  sendRaw(
    agentId: string,
    commandId: number,
    payload: Uint8Array,
    commandLine?: string,
  ): Promise<AgentTaskQueued>;
  /** 按游标读取输出；`since` 省略时全量返回（0 是合法游标，必须原样传）。 */
  output(agentId: string, since?: number): Promise<AgentOutputPage>;
  /** 按三种语义之一结束会话。 */
  kill(agentId: string, mode: AgentKillMode): Promise<AgentKillResult>;
  /** 读取单个会话记录，卸载流程用它判断 agent 是否已停止回调。 */
  show(agentId: string): Promise<AgentShowRecord>;
}

/**
 * 默认 gateway：直接调用 Tauri command。
 *
 * `commands.ts` 内部已对 `@tauri-apps/api/core` 做惰性加载，静态导入在
 * Node 单测环境同样安全，同时避免 Vite 静态/动态混用告警。
 */
export const defaultAgentGateway: AgentGateway = {
  async task(_agentId, body) {
    // 命令体原样透传：`agent_task` 只校验它是 JSON 对象。
    return agentTask<AgentTaskQueued>(body);
  },
  async sendRaw(agentId, commandId, payload, commandLine) {
    return agentSendRaw<AgentTaskQueued>(agentId, commandId, payload, commandLine);
  },
  async output(agentId, since) {
    return agentOutput<AgentOutputPage>(agentId, since);
  },
  async kill(agentId, mode) {
    return agentKill<AgentKillResult>({ agentId, mode });
  },
  async show(agentId) {
    return agentShow<AgentShowRecord>(agentId);
  },
};

/**
 * 通用命令的 `CommandID`：`DemonCommand::CommandProc` = 0x1010 的十进制 4112。
 * 取值与 common/src/demon/commands.rs 的 COMMAND_PROC_CREATE_ID 一致。
 */
const COMMAND_PROC_CREATE_ID = "4112";

/**
 * 截图的 `CommandID`：`DemonCommand::CommandScreenshot` = 2510。
 * 取值与 common/src/demon/commands.rs 的 COMMAND_SCREENSHOT_ID 一致。
 */
const COMMAND_SCREENSHOT_ID = "2510";

/**
 * 信息收集命令号：`DemonCommand::CommandNet` = 2100。
 * 子命令 10–13 为只读收集：安全产品、代理/过滤、系统信息、已安装软件。
 */
const COMMAND_NET_ID = "2100";

/** 信息收集子命令编号（`CommandNet` payload 的第一个 LE u32）。 */
export const RECON_SUBCOMMANDS = {
  securityProducts: 10,
  proxyFilters: 11,
  systemInfo: 12,
  installedSoftware: 13,
} as const;

/** 信息收集子命令的中文显示名。 */
export const RECON_SUBCOMMAND_LABELS: Record<number, string> = {
  [RECON_SUBCOMMANDS.securityProducts]: "安全产品检测",
  [RECON_SUBCOMMANDS.proxyFilters]: "代理与过滤检测",
  [RECON_SUBCOMMANDS.systemInfo]: "系统信息",
  [RECON_SUBCOMMANDS.installedSoftware]: "已安装软件",
};

/**
 * 下发一条只读信息收集子命令。
 *
 * 任务体用 `PayloadBase64` 传 `[subcommand u32 LE]`，经 core 的
 * `raw_task_payload` 旁路原样送到 agent；子命令 1–9 仍兼容旧网络枚举。
 */
export async function taskReconWith(
  gateway: AgentGateway,
  agentId: string,
  subcommand: number,
): Promise<AgentTaskQueued> {
  if (!Number.isInteger(subcommand) || subcommand < 0 || subcommand > MAX_U32) {
    throw new Error(`无效信息收集子命令：${subcommand}`);
  }
  const payload = new Uint8Array(4);
  new DataView(payload.buffer).setUint32(0, subcommand, true);
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let base64 = "";
  for (let i = 0; i < payload.length; i += 3) {
    const b0 = payload[i];
    const b1 = i + 1 < payload.length ? payload[i + 1] : 0;
    const b2 = i + 2 < payload.length ? payload[i + 2] : 0;
    base64 += alphabet[b0 >> 2];
    base64 += alphabet[((b0 & 3) << 4) | (b1 >> 4)];
    base64 += i + 1 < payload.length ? alphabet[((b1 & 15) << 2) | (b2 >> 6)] : "=";
    base64 += i + 2 < payload.length ? alphabet[b2 & 63] : "=";
  }
  const body: AgentTaskRequest = {
    TaskID: "",
    CommandID: COMMAND_NET_ID,
    CommandLine: RECON_SUBCOMMAND_LABELS[subcommand] ?? `信息收集子命令 ${subcommand}`,
    DemonID: agentId.toUpperCase(),
    PayloadBase64: base64,
  };
  return sendAgentTaskWith(gateway, agentId, body);
}

const MAX_U32 = 0xffffffff;

/**
 * 向指定 agent 下发一条任务（可注入 gateway，便于测试；明文 UTF-8 直传，零 Base64）。
 *
 * @param gateway 通道实现
 * @param agentId agent id，8 位十六进制（可带 0x 前缀，Rust 侧会规范化）
 * @param commandLine 要执行的命令行，如 `whoami`
 * @param kind 命令类别：`shell`（默认，走 CommandProc create）或 `screenshot`
 * @returns 任务 id 与实际入队条数
 */
export async function taskAgentWith(
  gateway: AgentGateway,
  agentId: string,
  commandLine: string,
  kind: AgentTaskKind = "shell",
  options: TaskAgentOptions = {},
): Promise<AgentTaskQueued> {
  // TaskID 发空串，由后端 next_task_id() 自动分配；
  // CommandID 必须是非空十进制数字串，否则后端拒绝该任务。
  const body: AgentTaskRequest =
    kind === "screenshot"
      ? {
          TaskID: "",
          CommandID: COMMAND_SCREENSHOT_ID,
          CommandLine: commandLine,
          DemonID: agentId.toUpperCase(),
        }
      : {
          TaskID: "",
          CommandID: COMMAND_PROC_CREATE_ID,
          CommandLine: commandLine,
          DemonID: agentId.toUpperCase(),
          SubCommand: "create",
          Command: commandLine,
          ...(options.program ? { Program: options.program } : {}),
          Piped: options.piped ?? true,
        };
  return sendAgentTaskWith(gateway, agentId, body);
}

/**
 * 下发任意 agent 任务（可注入 gateway）。
 *
 * 与 `taskAgentWith` 的区别：这里不包装命令行，直接把调用方构造好的
 * `AgentTaskRequest` 原样交给 `agent_task`。文件浏览、进程列表这类需要
 * 指定 `CommandID` / `SubCommand` / `Arguments` 的命令走这个入口。
 *
 * @param gateway 通道实现
 * @param agentId agent id，8 位十六进制
 * @param body 完整的任务请求体（字段名必须与 Rust `AgentTaskInfo` 一致）
 * @returns 任务 id 与实际入队条数
 */
export async function sendAgentTaskWith(
  gateway: AgentGateway,
  agentId: string,
  body: AgentTaskRequest,
): Promise<AgentTaskQueued> {
  return gateway.task(agentId, body);
}


/** 任务类别：通用 shell 命令走 CommandProc create，截图走 CommandScreenshot。 */
export type AgentTaskKind = "shell" | "screenshot";

/** `taskAgentWith` 的可选开关。 */
export interface TaskAgentOptions {
  /**
   * 是否把子进程 stdout/stderr 接回 agent，默认 true。
   *
   * 需要子进程在 Agent 退出后继续运行时必须设为 false：piped=true 时
   * agent 会把子进程登记成 TRACK_PROCESS 任务，退出清理阶段调用 JobKill
   * 把它 TerminateProcess。Demon 卸载走 CommandExit，不使用该参数。
   */
  piped?: boolean;
  /** 可选原生 Shell 程序路径（如 `powershell.exe`、`/bin/bash`），省略时由后端按平台回退。 */
  program?: string;
}

/**
 * 拉取 agent 输出（可注入 gateway，便于测试）。
 *
 * @param gateway 通道实现
 * @param agentId agent id
 * @param since 游标：只取行号严格大于该值的条目；省略时从头全量返回
 */
export async function fetchAgentOutputWith(
  gateway: AgentGateway,
  agentId: string,
  since?: number,
): Promise<AgentOutputPage> {
  // since 为 0 时也要传给后端（0 是合法游标），因此只判断 undefined。
  return gateway.output(agentId, since);
}

/** 生产环境封装：用默认 gateway 下发任务。 */
export function taskAgent(
  agentId: string,
  commandLine: string,
  kind: AgentTaskKind = "shell",
  options: TaskAgentOptions = {},
): Promise<AgentTaskQueued> {
  return taskAgentWith(defaultAgentGateway, agentId, commandLine, kind, options);
}

/** 生产环境封装：用默认 gateway 拉取 agent 输出。 */
export function fetchAgentOutput(agentId: string, since?: number): Promise<AgentOutputPage> {
  return fetchAgentOutputWith(defaultAgentGateway, agentId, since);
}

/**
 * 输入注入通道的命令号：`DemonCommand::CommandInput` = 2600。
 * 与 `common/src/demon/commands.rs` 的 `COMMAND_INPUT_ID` 一致。
 */
export const COMMAND_INPUT_ID = "2600";

/**
 * 向指定 agent 下发一批已编码的 2600 输入事件（Tauri 2 原始二进制 IPC，零 Base64）。
 *
 * @param agentId 目标 agent id（8 位十六进制，大小写均可）
 * @param batchBytes `encodeInputBatch` 产出的整批原始字节
 * @returns 入队结果（任务 id 与实际作业条数）
 */
export async function sendScreenInput(agentId: string, batchBytes: Uint8Array): Promise<AgentTaskQueued> {
  return agentSendRaw<AgentTaskQueued>(agentId, Number(COMMAND_INPUT_ID), batchBytes, "screen-input");
}

/**
 * 剪切板通道的命令号：`DemonCommand::CommandClipboard` = 2610。
 * 与 `common/src/clipboard/codec.rs` 的操作码表同源。
 */
export const CLIPBOARD_COMMAND_ID = "2610";

/**
 * 向指定 agent 下发一次 2610 剪切板操作（Tauri 2 原始二进制 IPC，零 Base64）。
 *
 * 命令体是 `[op u8][len u32 BE][utf8]` 原始字节，由 Rust 侧校验后再入队。
 * 回执不进本函数的返回值：结果按游标从 `agent_output` 里取，
 * 由 `pickClipboardResponse` + 页面轮询拼装（见 useScreenClipboard）。
 *
 * @param agentId 目标 agent id（8 位十六进制）
 * @param op `get` 读取目标剪切板，`set` 写入目标剪切板
 * @param text `set` 的目标文本；`get` 必须省略或传空串
 * @returns 入队结果（任务 id 与实际作业条数）
 * @throws RangeError 文本超过 256 KiB，或 `get` 携带了文本
 */
export async function sendClipboard(agentId: string, op: "get" | "set", text = ""): Promise<AgentTaskQueued> {
  const bytes = encodeClipboardRequest(op === "get" ? CLIPBOARD_OP_GET : CLIPBOARD_OP_SET, text);
  return agentSendRaw<AgentTaskQueued>(
    agentId,
    Number(CLIPBOARD_COMMAND_ID),
    bytes,
    op === "get" ? "clipboard-get" : "clipboard-set",
  );
}
