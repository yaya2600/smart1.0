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
} from "./agentTypes";

/**
 * agent 操作的最小通道接口。
 *
 * 抽出它的目的：单元测试需要在不启动 Tauri、不启动 Rust 后端的前提下
 * 验证命令体组装与游标传递；业务代码也只依赖这个窄接口而非具体传输实现。
 */
export interface AgentGateway {
  /** 下发一条完整任务体，返回入队结果。 */
  task(agentId: string, body: AgentTaskRequest): Promise<AgentTaskQueued>;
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
 * 导入方式说明（重要）：commands 模块在真正 invoke 时会加载
 * `@tauri-apps/api/core`，node 单测环境没有 Tauri 运行时。
 * 因此这里改成函数体内的动态 import：只有真正调用命令时才加载，
 * 单测只注入假 gateway，永远不会触达这条链。
 */
export const defaultAgentGateway: AgentGateway = {
  async task(_agentId, body) {
    // 命令体原样透传：`agent_task` 只校验它是 JSON 对象。
    const { agentTask } = await import("./commands");
    return agentTask<AgentTaskQueued>(body);
  },
  async output(agentId, since) {
    const { agentOutput } = await import("./commands");
    return agentOutput<AgentOutputPage>(agentId, since);
  },
  async kill(agentId, mode) {
    const { agentKill } = await import("./commands");
    return agentKill<AgentKillResult>({ agentId, mode });
  },
  async show(agentId) {
    const { agentShow } = await import("./commands");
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
 * Windows `cmd.exe` 全路径：作为 `CommandProc` create 载荷的 program 段。
 * 与 common/src/demon/commands.rs 的 WINDOWS_CMD_EXE_PATH 一致。
 */
const WINDOWS_CMD_EXE_PATH = "C:\\Windows\\System32\\cmd.exe";

/**
 * 把用户命令行包装成 `CommandProc` create 的五段式 `Args`。
 *
 * 格式：`{state};{verbose};{piped};{program};{base64(cmd_tail)}`
 * - state/verbose/piped 固定 `0` / `TRUE` / `TRUE`（与 Rust 参考实现相同）；
 * - program 固定为 cmd.exe 全路径，让 agent 在空 `%PATH%` 下也能起进程；
 * - cmd_tail 为 `/c <命令行>`，经 UTF-8 base64 编码。
 *
 * 之所以不用浏览器内置 `btoa`：它对非 ASCII 会抛错，
 * 而命令行里可能出现中文路径或参数，因此手动走 UTF-8 → base64。
 *
 * @param commandLine 原始命令行，允许带 `cmd.exe /c` 前缀（会被剥掉避免嵌套）
 * @returns 五段式 Args 字符串
 */
export function buildProcCreateArgs(commandLine: string, piped: boolean): string {
  const CMD_EXE_C = "cmd.exe /c";
  let inner = commandLine.trimStart();
  // 大小写不敏感地剥掉已有的 `cmd.exe /c` 前缀，否则会嵌套多一层 CMD
  if (inner.slice(0, CMD_EXE_C.length).toLowerCase() === CMD_EXE_C) {
    inner = inner.slice(CMD_EXE_C.length).trimStart();
  }
  inner = inner.trimEnd();
  // 末尾必须留一个空格，兼容 agent 侧对 `/c ` 前缀的匹配
  const cmdTail = `/c ${inner}`;
  const base64 = base64FromUtf8(cmdTail);
  return `0;TRUE;${piped ? "TRUE" : "FALSE"};${WINDOWS_CMD_EXE_PATH};${base64}`;
}

/** 把字符串按 UTF-8 编码后转 base64（浏览器与 node 均可用）。 */
export function base64FromUtf8(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

/**
 * 向指定 agent 下发一条任务（可注入 gateway，便于测试）。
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
          Args: buildProcCreateArgs(commandLine, options.piped ?? true),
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

/** 生产环境封装：下发任意 agent 任务。 */
export function sendAgentTask(agentId: string, body: AgentTaskRequest): Promise<AgentTaskQueued> {
  return sendAgentTaskWith(defaultAgentGateway, agentId, body);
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
): Promise<AgentTaskQueued> {
  return taskAgentWith(defaultAgentGateway, agentId, commandLine, kind);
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
 * 向指定 agent 下发一批已编码的 2600 输入事件。
 *
 * 复用 `agent_exec` 的扩展路径（`commandId` + `payloadBase64`），
 * 不新增 Tauri 命令：Master 侧只是把 base64 原样塞进任务体，
 * 由 core 的 `command_enc` 校验批次长度与事件条数后入队。
 *
 * 为什么不是 `agent_task`：`agent_exec` 已经做了「有扩展键才走会话命令」
 * 的分流，且允许空 `command`；走它可以让输入通道与屏幕流保持同一入口。
 *
 * @param agentId 目标 agent id（8 位十六进制，大小写均可）
 * @param batchBase64 `encodeInputBatch` 产出的整批字节的 base64
 * @returns 入队结果（任务 id 与实际作业条数）
 */
export async function sendScreenInput(agentId: string, batchBase64: string): Promise<AgentTaskQueued> {
  // commands 模块在真正 invoke 时才加载 `@tauri-apps/api/core`，
  // node 单测环境没有 Tauri 运行时，因此必须函数体内动态 import。
  const { agentExec } = await import("./commands");
  return agentExec<AgentTaskQueued>({
    agentId,
    // 命令行只用于日志与任务列表展示，agent 侧按 CommandID 分派
    command: "screen-input",
    commandId: COMMAND_INPUT_ID,
    payloadBase64: batchBase64,
    wait: false,
  });
}

/**
 * 剪切板通道的命令号：`DemonCommand::CommandClipboard` = 2610。
 * 与 `common/src/clipboard/codec.rs` 的操作码表同源。
 */
export const CLIPBOARD_COMMAND_ID = "2610";

/**
 * 向指定 agent 下发一次 2610 剪切板操作。
 *
 * 与 2600 输入通道共用 `agent_exec` 的扩展路径：命令体不是命令行，而是
 * `[op u8][len u32 BE][utf8]` 原始字节的 base64。core 的 `command_enc`
 * 会解码并严格复核后再入队，前端不做二次校验之外的裁剪。
 *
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
  // 三个模块都按需加载：单测环境没有 Tauri 运行时，静态 import 会把
  // `@tauri-apps/api/core` 一起拖进 node 进程。
  const { agentExec } = await import("./commands");
  const { base64FromBytes } = await import("./screenInput");
  const { encodeClipboardRequest, CLIPBOARD_OP_GET, CLIPBOARD_OP_SET } = await import("./clipboardCodec");
  const bytes = encodeClipboardRequest(op === "get" ? CLIPBOARD_OP_GET : CLIPBOARD_OP_SET, text);
  return agentExec<AgentTaskQueued>({
    agentId,
    // 命令行只用于任务列表展示，agent 侧按 CommandID 分派
    command: op === "get" ? "clipboard-get" : "clipboard-set",
    commandId: CLIPBOARD_COMMAND_ID,
    payloadBase64: base64FromBytes(bytes),
    wait: false,
  });
}
