// 中继弹窗的纯表单层：默认值、错误结构与本地校验。
//
// 单独成文件的原因：
// - SOCKS5 面板与 rportfwd 面板共享同一套字段错误结构；
// - 校验口径必须与 Rust 侧 `commands/sockets.rs` 一致：
//   端口是 1..=65535 的十进制整数，地址是点分十进制 IPv4；
// - 纯函数不依赖 React，便于直接单测。

import { isIpv4, parsePort } from "./socketsApi";

/** rportfwd 默认绑定地址：0.0.0.0 表示 agent 监听全部网卡，便于外部回连。 */
export const DEFAULT_BIND_IP = "0.0.0.0";

/** SOCKS5 行内操作的忙碌键前缀。 */
export const SOCKS_BUSY_PREFIX = "socks:";

/** 反向端口转发行内操作的忙碌键前缀。 */
export const RPORT_BUSY_PREFIX = "rport:";

/** 单个字段的错误文案；对应字段为空表示通过。 */
export interface RelayFieldErrors {
  /** SOCKS5 本地监听地址错误 */
  socksBindAddr?: string;
  /** SOCKS5 本地监听端口错误 */
  socksPort?: string;
  /** rportfwd 绑定地址错误 */
  bindIp?: string;
  /** rportfwd 绑定端口错误 */
  bindPort?: string;
  /** rportfwd 目标地址错误 */
  forwardIp?: string;
  /** rportfwd 目标端口错误 */
  forwardPort?: string;
}

/** rportfwd 表单的四个字符串字段。 */
export interface RportfwdFormValues {
  /** agent 侧绑定地址 */
  bindIp: string;
  /** agent 侧绑定端口 */
  bindPort: string;
  /** 转发目标地址 */
  forwardIp: string;
  /** 转发目标端口 */
  forwardPort: string;
}

/** SOCKS5 表单的两个字符串字段。 */
export interface SocksFormValues {
  /** master 侧监听地址，点分十进制 IPv4 */
  bindAddr: string;
  /** master 侧监听端口 */
  port: string;
}

/** 校验 SOCKS5 监听地址 + 端口；通过时返回空对象。 */
export function validateSocks(values: SocksFormValues): RelayFieldErrors {
  const errors: RelayFieldErrors = {};
  const parsed = parsePort(values.port);
  if (!isIpv4(values.bindAddr)) errors.socksBindAddr = "监听地址必须是点分十进制 IPv4";
  if (!parsed.ok) errors.socksPort = parsed.error;
  return errors;
}

/** 只校验 SOCKS5 端口；保留给仅编辑端口的调用点。 */
export function validateSocksPort(input: string): RelayFieldErrors {
  const parsed = parsePort(input);
  return parsed.ok ? {} : { socksPort: parsed.error };
}

/** 一次校验 rportfwd 全部字段，避免用户改一个提交一次。 */
export function validateRportfwd(values: RportfwdFormValues): RelayFieldErrors {
  const errors: RelayFieldErrors = {};
  const bindPort = parsePort(values.bindPort);
  const forwardPort = parsePort(values.forwardPort);
  if (!isIpv4(values.bindIp)) errors.bindIp = "绑定地址必须是点分十进制 IPv4";
  if (!bindPort.ok) errors.bindPort = bindPort.error;
  if (!isIpv4(values.forwardIp)) errors.forwardIp = "目标地址必须是点分十进制 IPv4";
  if (!forwardPort.ok) errors.forwardPort = forwardPort.error;
  return errors;
}

/** 错误对象是否为空；提交前用它短路。 */
export function hasFieldErrors(errors: RelayFieldErrors): boolean {
  return Object.keys(errors).length > 0;
}
