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

/** 把 agent id 规范化后拼进路径：小写 hex 原样传递，服务端大小写都能解析。 */
function agentPath(agentId: string, suffix: string): string {
  return `${AGENTS_PATH}/${encodeURIComponent(agentId)}${suffix}`;
}

/**
 * 向指定 agent 下发一条任务（可注入 gateway，便于测试）。
 *
 * @param gateway 网络实现
 * @param agentId agent id，8 位十六进制（可带 0x 前缀，服务端会规范化）
 * @param commandLine 命令行，如 `shell whoami`
 * @param command 可选命令名，服务端据此选择回调处理分支
 * @returns 202 响应体：任务 id 与实际入队条数
 */
export async function taskAgentWith(
  gateway: AgentGateway,
  agentId: string,
  commandLine: string,
  command?: string,
): Promise<AgentTaskQueued> {
  const body: AgentTaskRequest = {
    CommandLine: commandLine,
    DemonID: agentId.toUpperCase(),
    ...(command ? { Command: command } : {}),
  };
  // 注意：服务端返回 202，Rust 侧代理把它当 2xx 正常返回 JSON。
  const text = await gateway.send("POST", agentPath(agentId, "/task"), JSON.stringify(body));
  return JSON.parse(text) as AgentTaskQueued;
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
export function taskAgent(agentId: string, commandLine: string, command?: string): Promise<AgentTaskQueued> {
  return taskAgentWith(defaultAgentGateway, agentId, commandLine, command);
}

/** 生产环境封装：用默认 gateway 拉取输出。 */
export function fetchAgentOutput(agentId: string, since?: number): Promise<AgentOutputPage> {
  return fetchAgentOutputWith(defaultAgentGateway, agentId, since);
}
