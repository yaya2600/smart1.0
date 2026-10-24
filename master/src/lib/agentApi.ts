//! agent 任务下发与输出轮询的 REST 客户端。
//!
//! 交互终端的取数模型是「下发一次 + 按游标增量拉取」：
//! teamserver 把每条 agent 响应写进 SQLite，前端用 `since` 游标只捞新增行，
//! 因此不需要长连接，刷新页面也不会丢历史（游标归零即可全量重放）。
//!
//! 网络动作统一收敛到 AgentGateway 接口：生产环境用走 Tauri 代理的默认实现，
//! 单元测试则注入假 gateway（见 agentApi.test.ts），避免在 node 里触碰 invoke。

import type { AgentOutputPage, AgentTaskQueued, AgentTaskRequest } from "./agentTypes";

/**
 * agent REST 调用的最小网络接口。
 *
 * 抽出它的目的：单元测试需要在不启动 Tauri、不启动 teamserver 的前提下
 * 验证路径与请求体组装；业务代码也只依赖这个窄接口而非具体传输实现。
 */
export interface AgentGateway {
  /** 发起一次请求，`body` 为已序列化的 JSON 文本（无请求体时为 undefined）。 */
  send(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: string): Promise<string>;
}

/**
 * 默认 gateway：经 Rust 侧 api_get / api_request 代理访问 teamserver。
 *
 * 这里刻意使用返回「原始响应文本」的 apiGet / apiSend，而不是已解析 JSON 的
 * apiGetJson / apiSendJson：gateway 契约是文本进文本出，由调用方按需 JSON.parse，
 * 这样测试与生产走同一条解析路径，不会出现「测试过、线上挂」的分裂。
 *
 * 导入方式说明（重要）：apiClient 顶层 `import { invoke } from "@tauri-apps/api/core"`，
 * 在 node 单测环境里没有 Tauri 运行时，一旦被静态导入链拉进来就会 ERR_MODULE_NOT_FOUND。
 * 因此这里改成函数体内的动态 import：只有真正发起网络请求时才加载，
 * 单测只注入假 gateway，永远不会触达这条链。
 */
export const defaultAgentGateway: AgentGateway = {
  async send(method, path, body) {
    const { apiGet, apiSend } = await import("./apiClient");
    if (method === "GET") {
      // Rust 侧 GET 代理不支持请求体，直接传路径。
      return apiGet(path);
    }
    return apiSend(method, path, body ? JSON.parse(body) : undefined);
  },
};

/** teamserver agent 任务接口的路径前缀。 */
const AGENTS_PATH = "/api/v1/agents";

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
function buildProcCreateArgs(commandLine: string, piped: boolean): string {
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
function base64FromUtf8(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

/** 把 agent id 规范化后拼进路径：小写 hex 原样传递，服务端大小写都能解析。 */
function agentPath(agentId: string, suffix: string): string {
  return `${AGENTS_PATH}/${encodeURIComponent(agentId)}${suffix}`;
}

/**
 * 向指定 agent 下发一条任务（可注入 gateway，便于测试）。
 *
 * @param gateway 网络实现
 * @param agentId agent id，8 位十六进制（可带 0x 前缀，服务端会规范化）
 * @param commandLine 要执行的命令行，如 `whoami`
 * @param kind 命令类别：`shell`（默认，走 CommandProc create）或 `screenshot`
 * @returns 202 响应体：任务 id 与实际入队条数
 */
export async function taskAgentWith(
  gateway: AgentGateway,
  agentId: string,
  commandLine: string,
  kind: AgentTaskKind = "shell",
  options: TaskAgentOptions = {},
): Promise<AgentTaskQueued> {
  // TaskID 发空串，由服务端 next_task_id() 自动分配；
  // CommandID 必须是非空十进制数字串，否则服务端 400 invalid numeric command id。
  const body: AgentTaskRequest =
    kind === "screenshot"
      ? { TaskID: "", CommandID: COMMAND_SCREENSHOT_ID, CommandLine: commandLine, DemonID: agentId.toUpperCase() }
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
 * `AgentTaskRequest` 原样发给 teamserver。文件浏览、进程列表这类需要
 * 指定 `CommandID` / `SubCommand` / `Arguments` 的命令走这个入口。
 *
 * @param gateway 网络实现
 * @param agentId agent id，8 位十六进制
 * @param body 完整的任务请求体（字段名必须与 Rust `AgentTaskInfo` 一致）
 * @returns 202 响应体：任务 id 与实际入队条数
 */
export async function sendAgentTaskWith(
  gateway: AgentGateway,
  agentId: string,
  body: AgentTaskRequest,
): Promise<AgentTaskQueued> {
  // 注意：服务端返回 202，Rust 侧代理把它当 2xx 正常返回 JSON。
  const text = await gateway.send("POST", agentPath(agentId, "/task"), JSON.stringify(body));
  return JSON.parse(text) as AgentTaskQueued;
}

/** 生产环境封装：下发任意 agent 任务。 */
export function sendAgentTask(
  agentId: string,
  body: AgentTaskRequest,
): Promise<AgentTaskQueued> {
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
 * @param gateway 网络实现
 * @param agentId agent id
 * @param since 游标：只取行号严格大于该值的条目；省略时从头全量返回
 */
export async function fetchAgentOutputWith(
  gateway: AgentGateway,
  agentId: string,
  since?: number,
): Promise<AgentOutputPage> {
  // since 为 0 时也要传给服务端（0 是合法游标），因此只判断 undefined。
  const query = since === undefined ? "" : `?since=${since}`;
  const text = await gateway.send("GET", agentPath(agentId, `/output${query}`));
  return JSON.parse(text) as AgentOutputPage;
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
export function fetchAgentOutput(
  agentId: string,
  since?: number,
): Promise<AgentOutputPage> {
  return fetchAgentOutputWith(defaultAgentGateway, agentId, since);
}
