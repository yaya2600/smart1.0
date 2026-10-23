//! 屏幕流（2590）启停命令。
//!
//! 为什么由 master 主动下发：agent 不会自己开始推流，只有收到 2590
//! 且载荷首字节为 1 时才创建 DXGI/MF 管道。屏幕页打开即下发启动、
//! 离开页面下发停止，避免 agent 在没人看的时候持续占用 GPU 和带宽。
//!
//! 协议细节见 docs/SCREEN-STREAM-PROTOCOL.md：
//! - CommandID 2590（`DemonCommand::CommandScreenStream`）；
//! - 载荷只有 1 字节动作位：0x01 启动、0x00 停止，走 `PayloadBase64` 透传。
import type { AgentGateway } from "./agentApi.ts";
import { defaultAgentGateway, sendAgentTaskWith } from "./agentApi.ts";
import type { AgentTaskQueued, AgentTaskRequest } from "./agentTypes.ts";

/**
 * 屏幕流命令 id：`DemonCommand::CommandScreenStream` = 2590。
 *
 * 取值与 common/src/demon/commands.rs 的 `COMMAND_SCREEN_STREAM_ID` 一致；
 * 十进制字符串是 teamserver 要求的格式（非空数字串）。
 */
export const SCREEN_STREAM_COMMAND_ID = "2590";

/** 启动动作的 base64：单字节 0x01。 */
export const SCREEN_STREAM_START_PAYLOAD = "AQ==";

/** 停止动作的 base64：单字节 0x00。 */
export const SCREEN_STREAM_STOP_PAYLOAD = "AA==";

/**
 * 构造 2590 任务请求体。
 *
 * `TaskID` 留空由服务端分配；`CommandLine` 只用于审计日志可读性，
 * agent 侧只看 `PayloadBase64`。
 *
 * @param agentId agent id（8 位十六进制，可带 0x 前缀）
 * @param start true=启动推流，false=停止推流
 */
export function buildScreenStreamTask(agentId: string, start: boolean): AgentTaskRequest {
  return {
    TaskID: "",
    CommandID: SCREEN_STREAM_COMMAND_ID,
    CommandLine: start ? "screen-stream start" : "screen-stream stop",
    DemonID: agentId.toUpperCase(),
    PayloadBase64: start ? SCREEN_STREAM_START_PAYLOAD : SCREEN_STREAM_STOP_PAYLOAD,
  };
}

/**
 * 下发 2590 启停命令（可注入 gateway，便于单测）。
 *
 * @param gateway 网络实现
 * @param agentId 目标 agent id
 * @param start true=启动推流，false=停止推流
 * @returns 202 响应体：任务 id 与实际入队条数
 */
export function setScreenStreamWith(
  gateway: AgentGateway,
  agentId: string,
  start: boolean,
): Promise<AgentTaskQueued> {
  return sendAgentTaskWith(gateway, agentId, buildScreenStreamTask(agentId, start));
}

/** 生产环境封装：启动推流。 */
export function startScreenStream(agentId: string): Promise<AgentTaskQueued> {
  return setScreenStreamWith(defaultAgentGateway, agentId, true);
}

/** 生产环境封装：停止推流。 */
export function stopScreenStream(agentId: string): Promise<AgentTaskQueued> {
  return setScreenStreamWith(defaultAgentGateway, agentId, false);
}