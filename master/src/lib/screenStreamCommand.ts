//! 屏幕流（2590）启停命令。
//!
//! 为什么由 master 主动下发：agent 不会自己开始推流，只有收到 2590
//! 且载荷首字节为 1 时才创建 DXGI/MF 管道。屏幕页打开即下发启动、
//! 离开页面下发停止，避免 agent 在没人看的时候持续占用 GPU 和带宽。
//!
//! 协议细节见 docs/SCREEN-STREAM-PROTOCOL.md：
//! - CommandID 2590（`DemonCommand::CommandScreenStream`）；
//! - 载荷首字节是动作位：1 启动、0 停止，经 `agent_send_raw` 原样透传原始字节（零 Base64）；
//! - 只发 1 字节时 agent 回落到回调地址 + 默认端口（旧行为）；
//! - 启动载荷可再带 UDP 端点：`[action][port_hi][port_lo]`，
//!   末尾追加 `[host_len][host_utf8...]` 时 agent 使用显式主机。
//!   M1/U3 契约要求 master 从本机 Core 健康快照拿
//!   `screen_udp_port` / `screen_udp_host`，不在 UI 里硬编码端口。
import type { AgentGateway } from "./agentApi.ts";
import { defaultAgentGateway } from "./agentApi.ts";
import type { AgentTaskQueued } from "./agentTypes.ts";

/**
 * 屏幕流命令 id：`DemonCommand::CommandScreenStream` = 2590。
 *
 * 取值与 common/src/demon/commands.rs 的 `COMMAND_SCREEN_STREAM_ID` 一致。
 */
export const SCREEN_STREAM_COMMAND_ID = "2590";

/** 动作位：1 = 启动推流。与 agent 侧 2590 解码逻辑一致。 */
const SCREEN_STREAM_ACTION_START = 1;

/** 动作位：0 = 停止推流。 */
const SCREEN_STREAM_ACTION_STOP = 0;

/** UDP 端口下界：0 不是合法监听端口，从 1 起算。 */
export const SCREEN_UDP_PORT_MIN = 1;

/** UDP 端口上界：协议字段是 u16，无符号最大值 65535。 */
export const SCREEN_UDP_PORT_MAX = 65535;

/**
 * host_len 是单字节字段，主机名按 UTF-8 编码后最多 255 字节。
 * 注意这是字节数，不是字符数：一个汉字通常占 3 字节。
 */
const SCREEN_UDP_HOST_MAX_BYTES = 255;

/** 含端口的最小启动载荷长度：action + port_hi + port_lo。 */
const SCREEN_UDP_PAYLOAD_LEN_WITH_PORT = 3;

/** 含主机名的启动载荷头长度：action + port_hi + port_lo + host_len。 */
const SCREEN_UDP_PAYLOAD_HEADER_LEN = 4;

/** u16 取高字节的位移位数（一个字节 8 位）。 */
const UINT16_HIGH_SHIFT = 8;

/** 取低 8 位用的掩码。 */
const BYTE_MASK = 0xff;

/** 推流目标帧率下限，单位 fps（与 Specter `STREAM_TARGET_FPS_MIN` 对齐）。 */
export const SCREEN_STREAM_FPS_MIN = 1;

/** 推流目标帧率上限，单位 fps（与 Specter `STREAM_TARGET_FPS_MAX` 对齐）。 */
export const SCREEN_STREAM_FPS_MAX = 120;

/** 默认推流目标帧率，单位 fps（与 Specter `STREAM_TARGET_FPS_DEFAULT` 对齐）。 */
export const SCREEN_STREAM_DEFAULT_FPS = 60;

/** 界面提供的常用帧率档位。 */
export const SCREEN_STREAM_FPS_PRESETS = [30, 60, 90] as const;

/** 端口高字节在载荷中的下标。 */
const SCREEN_UDP_PORT_HIGH_OFFSET = 1;

/** 端口低字节在载荷中的下标。 */
const SCREEN_UDP_PORT_LOW_OFFSET = 2;

/** host_len 字节在载荷中的下标。 */
const SCREEN_UDP_HOST_LEN_OFFSET = 3;

/** 主机名字节在载荷中的起始下标。 */
const SCREEN_UDP_HOST_BYTES_OFFSET = 4;

/**
 * 屏幕流 UDP 端点。
 *
 * 本机 Core 在健康快照里通告自己的屏幕 UDP 监听地址；
 * master 把这份地址透传给 agent，agent 才能把视频包发到正确的端口。
 */
export interface ScreenUdpEndpoint {
  /** UDP 监听端口，合法范围 1..=65535（u16）。 */
  port: number;
  /**
   * UDP 监听主机（IP 或域名），按 UTF-8 编码。
   * 省略或空串表示不写 host 段，agent 继续用回调地址补主机部分。
   */
  host?: string;
}

/** 只用端口构造 3 字节启动载荷（action + 大端 u16）。 */
function portOnlyPayload(portHigh: number, portLow: number): Uint8Array {
  const payload = new Uint8Array(SCREEN_UDP_PAYLOAD_LEN_WITH_PORT);
  payload[0] = SCREEN_STREAM_ACTION_START;
  payload[SCREEN_UDP_PORT_HIGH_OFFSET] = portHigh;
  payload[SCREEN_UDP_PORT_LOW_OFFSET] = portLow;
  return payload;
}

/** 校验目标帧率；缺省时返回 undefined，非法值抛 RangeError。 */
function validateTargetFps(targetFps?: number): number | undefined {
  if (targetFps === undefined) return undefined;
  if (
    !Number.isInteger(targetFps) ||
    targetFps < SCREEN_STREAM_FPS_MIN ||
    targetFps > SCREEN_STREAM_FPS_MAX
  ) {
    throw new RangeError(
      `屏幕流目标帧率非法：${String(targetFps)}，要求 ${SCREEN_STREAM_FPS_MIN}..=${SCREEN_STREAM_FPS_MAX} 的整数`,
    );
  }
  return targetFps;
}

/**
 * 构造 2590 载荷。
 *
 * 停止动作恒为单字节 0x00，忽略端点与帧率：agent 收到停止后直接关闭管道。
 * 启动动作：
 * - 不带 `targetFps` 时保持旧载荷形态（1 字节 / 3 字节 / 4+host_len 字节）；
 * - 显式带 `targetFps`（1..=120）时按 `[1][port_hi][port_lo][host_len][host...][fps]` 编码，
 *   老版本 agent 只读到 host 结尾自动忽略尾字节，新版本 agent 立即按指定帧率运行或热切换。
 */
export function buildScreenStreamPayload(
  start: boolean,
  endpoint?: ScreenUdpEndpoint,
  targetFps?: number,
): Uint8Array {
  if (!start) {
    return Uint8Array.of(SCREEN_STREAM_ACTION_STOP);
  }
  const fps = validateTargetFps(targetFps);
  if (endpoint === undefined) {
    if (fps === undefined) {
      return Uint8Array.of(SCREEN_STREAM_ACTION_START);
    }
    // 无端点但显式指定了帧率：port=0、host_len=0 让 agent 回落默认端点并采纳尾字节 fps。
    return Uint8Array.of(SCREEN_STREAM_ACTION_START, 0, 0, 0, fps);
  }

  const port = endpoint.port;
  if (!Number.isInteger(port) || port < SCREEN_UDP_PORT_MIN || port > SCREEN_UDP_PORT_MAX) {
    throw new RangeError(
      `屏幕流 UDP 端口非法：${String(port)}，要求 ${SCREEN_UDP_PORT_MIN}..=${SCREEN_UDP_PORT_MAX} 的整数`,
    );
  }

  const portHigh = (port >> UINT16_HIGH_SHIFT) & BYTE_MASK;
  const portLow = port & BYTE_MASK;

  // 主机名缺失或为空串：不带 fps 时写 3 字节，带 fps 时补 host_len=0 + fps。
  const host = endpoint.host ?? "";
  const hostBytes = host === "" ? new Uint8Array(0) : new TextEncoder().encode(host);
  const usableHostBytes = hostBytes.length > SCREEN_UDP_HOST_MAX_BYTES ? new Uint8Array(0) : hostBytes;

  if (usableHostBytes.length === 0 && fps === undefined) {
    return portOnlyPayload(portHigh, portLow);
  }

  const extraFpsBytes = fps === undefined ? 0 : 1;
  const payload = new Uint8Array(
    SCREEN_UDP_PAYLOAD_HEADER_LEN + usableHostBytes.length + extraFpsBytes,
  );
  payload[0] = SCREEN_STREAM_ACTION_START;
  payload[SCREEN_UDP_PORT_HIGH_OFFSET] = portHigh;
  payload[SCREEN_UDP_PORT_LOW_OFFSET] = portLow;
  payload[SCREEN_UDP_HOST_LEN_OFFSET] = usableHostBytes.length;
  if (usableHostBytes.length > 0) {
    payload.set(usableHostBytes, SCREEN_UDP_HOST_BYTES_OFFSET);
  }
  if (fps !== undefined) {
    payload[SCREEN_UDP_PAYLOAD_HEADER_LEN + usableHostBytes.length] = fps;
  }
  return payload;
}

/**
 * 把本机 Core 健康快照里的原始字段整理成可用端点。
 *
 * 取舍原则：端点是可选增强，任何异常都不能阻断推流。
 * - 端口缺失或非法 → undefined，调用方回落到单字节旧行为；
 * - 主机空串或全空白 → 只保留端口；
 * - 其余原样传递（主机名去掉首尾空白）。
 *
 * @param port 健康检查的 `screen_udp_port`
 * @param host 健康检查的 `screen_udp_host`
 */
export function normalizeScreenUdpEndpoint(
  port: number | null | undefined,
  host: string | null | undefined,
): ScreenUdpEndpoint | undefined {
  if (port === null || port === undefined) {
    return undefined;
  }
  if (!Number.isInteger(port) || port < SCREEN_UDP_PORT_MIN || port > SCREEN_UDP_PORT_MAX) {
    return undefined;
  }
  const trimmedHost = host?.trim() ?? "";
  return trimmedHost === "" ? { port } : { port, host: trimmedHost };
}

/**
 * 下发 2590 启停命令（可注入 gateway，便于单测；经 `sendRaw` 直传原始字节，零 Base64）。
 *
 * @param gateway 网络实现
 * @param agentId 目标 agent id
 * @param start true=启动推流，false=停止推流
 * @param endpoint 启动时使用的 UDP 端点；停止时忽略
 * @returns 入队结果：任务 id 与实际入队条数
 */
export function setScreenStreamWith(
  gateway: AgentGateway,
  agentId: string,
  start: boolean,
  endpoint?: ScreenUdpEndpoint,
  targetFps?: number,
): Promise<AgentTaskQueued> {
  return gateway.sendRaw(
    agentId,
    Number(SCREEN_STREAM_COMMAND_ID),
    buildScreenStreamPayload(start, endpoint, targetFps),
    start ? (targetFps ? `screen-stream start (${targetFps}fps)` : "screen-stream start") : "screen-stream stop",
  );
}

/** 生产环境封装：启动推流，可携带本机 Core 通告的 UDP 端点与目标帧率。 */
export function startScreenStream(
  agentId: string,
  endpoint?: ScreenUdpEndpoint,
  targetFps?: number,
): Promise<AgentTaskQueued> {
  return setScreenStreamWith(defaultAgentGateway, agentId, true, endpoint, targetFps);
}

/** 生产环境封装：停止推流（停止载荷永远是单字节，不需要端点）。 */
export function stopScreenStream(agentId: string): Promise<AgentTaskQueued> {
  return setScreenStreamWith(defaultAgentGateway, agentId, false);
}
