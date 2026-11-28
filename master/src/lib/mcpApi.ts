/**
 * MCP 客户端管理的 Tauri 桥。
 *
 * 只做客户端：连接用户配置的外部 MCP server，不对外提供 MCP 服务。
 */

import { CMD, call } from "./commands";

/** 传输方式；与 Rust 侧 `McpTransport` 序列化值一致。 */
export type McpTransport = "stdio" | "http" | "sse";

/** 连接状态。 */
export type McpServerStatus = "connected" | "error" | "disabled" | "unknown";

/** 一个 MCP 服务器的展示态。 */
export interface McpServerView {
  /** 用户起的名字，工具名前缀 `mcp__<name>__` 用它。 */
  name: string;
  /** 传输方式。 */
  transport: McpTransport;
  /** stdio 的启动命令；非 stdio 为 null。 */
  command: string | null;
  /** 连接地址；非 http / sse 为 null。 */
  url: string | null;
  /** 是否启用。 */
  enabled: boolean;
  /** 当前连接状态。 */
  status: McpServerStatus;
  /** 已发现的工具数量。 */
  toolCount: number;
  /** 最近一次错误摘要；正常时为 null。 */
  lastError: string | null;
}

/** 新增 / 更新服务器时的入参。 */
export interface McpServerConfig {
  /** 唯一名字。 */
  name: string;
  /** 传输方式。 */
  transport: McpTransport;
  /** stdio 命令。 */
  command?: string | null;
  /** stdio 参数。 */
  args?: string[];
  /** stdio 环境变量。 */
  env?: Record<string, string>;
  /** http / sse 地址。 */
  url?: string | null;
  /** 是否启用，缺省 true。 */
  enabled?: boolean;
}

/** 列出全部服务器与状态。 */
export function mcpListServers(): Promise<McpServerView[]> {
  return call<McpServerView[]>(CMD.mcpListServers);
}

/** 新增或同名更新一个服务器，返回更新后的完整列表。 */
export function mcpAddServer(config: McpServerConfig): Promise<McpServerView[]> {
  return call<McpServerView[]>(CMD.mcpAddServer, { config });
}

/** 移除一个服务器，返回更新后的完整列表。 */
export function mcpRemoveServer(name: string): Promise<McpServerView[]> {
  return call<McpServerView[]>(CMD.mcpRemoveServer, { name });
}

/** 重连并刷新工具清单；name 省略时刷新全部。 */
export function mcpRefresh(name?: string): Promise<McpServerView[]> {
  return call<McpServerView[]>(CMD.mcpRefresh, name === undefined ? {} : { name });
}
