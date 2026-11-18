//! 2610 剪切板协议的编解码（纯函数，可在 node 里直接跑单测）。
//!
//! Rust 侧实现在 `common/src/clipboard/codec.rs`，本文件只做同一套线上
//! 布局的 TS 镜像：请求 `[op u8][len u32 BE][utf8 text]`，
//! 响应 `[status u8][len u32 BE][utf8 text]`。
//! 之所以手写字节而不复用 `structuredClone` / `JSON`：agent 收到的是原始
//! 二进制载荷，任何包装层都会让 core 的严格长度校验失去意义。
//!
//! 协议边界（与 Rust 常量逐项对齐）：
//! - 单次文本上限 256 KiB，超限在发送端就抛 `RangeError`，不浪费一次往返；
//! - `Get` 必须带 0 长度，`Set` 才允许携带正文；
//! - 只有四个合法状态码，未知状态视为链路故障。

import type { AgentOutputEntry } from "./agentTypes";

/**
 * 剪切板命令号：`DemonCommand::CommandClipboard` = 2610。
 *
 * 下发时 `commandId` 必须是十进制字符串，回执里 `command_id` 是 number，
 * 两个口径都在本文件里定义，避免页面各处硬编码。
 */
export const CLIPBOARD_COMMAND_ID = "2610";

/** 回执条目里的数值命令号，用于过滤 `AgentOutputEntry.command_id`。 */
export const CLIPBOARD_COMMAND_ID_NUM = 2610;

/** 单次文本硬上限，单位字节；出处见 Rust `CLIPBOARD_MAX_BYTES`。 */
export const CLIPBOARD_MAX_BYTES = 256 * 1024;

/** 固定头长度：tag 1 字节 + 长度 4 字节。 */
export const CLIPBOARD_HEADER_LEN = 5;

/** 请求操作码：读取目标机器剪切板。 */
export const CLIPBOARD_OP_GET = 0;

/** 请求操作码：写入目标机器剪切板。 */
export const CLIPBOARD_OP_SET = 1;

/** 响应状态码：成功。 */
export const CLIPBOARD_STATUS_OK = 0;

/** 响应状态码：当前平台不支持（Wayland / 无 DISPLAY / 非 Windows-Linux 构建）。 */
export const CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM = 1;

/** 响应状态码：文本超过 256 KiB。 */
export const CLIPBOARD_STATUS_TOO_LARGE = 2;

/** 响应状态码：平台 API 调用失败。 */
export const CLIPBOARD_STATUS_FAILED = 3;

/** 前端使用的状态字面量；与页面 toast 三色一一对应。 */
export type ClipboardStatus = "ok" | "unsupported" | "too-large" | "failed";

/** 已解码的响应。 */
export interface ClipboardDecodedResponse {
  /** 归一化后的状态。 */
  status: ClipboardStatus;
  /** `ok` 时为读到的正文；`failed` 时为 agent 给出的中文原因；其余为空串。 */
  text: string;
}

/** 写 4 字节大端长度。 */
function writeU32BE(target: Uint8Array, offset: number, value: number): void {
  // 用位运算拆字节，避免依赖 DataView 的字节序参数；JS 位运算天然按 32 位处理，
  // 256 KiB 的长度远小于 2^31，不会触发符号位问题。
  target[offset] = (value >>> 24) & 0xff;
  target[offset + 1] = (value >>> 16) & 0xff;
  target[offset + 2] = (value >>> 8) & 0xff;
  target[offset + 3] = value & 0xff;
}

/** 读 4 字节大端长度。 */
function readU32BE(source: Uint8Array, offset: number): number {
  return (
    ((source[offset] << 24) >>> 0) +
    (source[offset + 1] << 16) +
    (source[offset + 2] << 8) +
    source[offset + 3]
  );
}

/** 把线上状态码翻译成页面使用的字面量；未知码直接抛错。 */
function statusFromByte(code: number): ClipboardStatus {
  switch (code) {
    case CLIPBOARD_STATUS_OK:
      return "ok";
    case CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM:
      return "unsupported";
    case CLIPBOARD_STATUS_TOO_LARGE:
      return "too-large";
    case CLIPBOARD_STATUS_FAILED:
      return "failed";
    default:
      throw new RangeError(`未知的剪切板状态码：${code}`);
  }
}

/**
 * 编码一条 2610 请求。
 *
 * @param op `CLIPBOARD_OP_GET` 或 `CLIPBOARD_OP_SET`
 * @param text `Set` 的目标文本；`Get` 必须留空
 * @throws RangeError 文本超过 256 KiB，或 `Get` 携带了非空文本
 */
export function encodeClipboardRequest(op: 0 | 1, text = ""): Uint8Array {
  if (op === CLIPBOARD_OP_GET && text !== "") {
    // Rust `decode_request` 会把这种包判成 GetWithPayload，提前拦下省一次往返。
    throw new RangeError("Get 请求不能携带文本");
  }
  const body = new TextEncoder().encode(text);
  if (body.length > CLIPBOARD_MAX_BYTES) {
    throw new RangeError(
      `剪切板文本 ${body.length} 字节，超过 ${CLIPBOARD_MAX_BYTES} 字节上限`,
    );
  }
  const out = new Uint8Array(CLIPBOARD_HEADER_LEN + body.length);
  out[0] = op;
  writeU32BE(out, 1, body.length);
  out.set(body, CLIPBOARD_HEADER_LEN);
  return out;
}

/**
 * 解码一条 2610 响应。
 *
 * 正常路径下页面并不需要它：core 的 `handle_clipboard_callback` 已经把
 * 状态翻译成 `response_type`（Good / Info / Error），正文放进 `output`。
 * 保留解码器是为了单测与故障排查——拿到原始 base64 时能自己验一遍。
 *
 * @throws RangeError 长度不足、长度字段与实际不符、超过上限、状态码未知、UTF-8 非法
 */
export function decodeClipboardResponse(bytes: Uint8Array): ClipboardDecodedResponse {
  if (bytes.length < CLIPBOARD_HEADER_LEN) {
    throw new RangeError(
      `响应只有 ${bytes.length} 字节，少于固定头 ${CLIPBOARD_HEADER_LEN} 字节`,
    );
  }
  const declared = readU32BE(bytes, 1);
  if (declared > CLIPBOARD_MAX_BYTES) {
    throw new RangeError(`长度字段 ${declared} 超过 ${CLIPBOARD_MAX_BYTES} 字节上限`);
  }
  const body = bytes.subarray(CLIPBOARD_HEADER_LEN);
  if (declared !== body.length) {
    throw new RangeError(`长度字段 ${declared} 与实际正文 ${body.length} 字节不符`);
  }
  // Node 的 TextDecoder 在 fatal 模式下对非法 UTF-8 抛 TypeError；浏览器实现
  // 也以 TypeError 表示编码错误。这里统一收口成 RangeError，保持本文件所有
  // 协议格式错误的异常类型一致，调用方不必按运行时分支捕获。
  let text: string;
  try {
    text = new TextDecoder("utf-8", { fatal: true }).decode(body);
  } catch {
    throw new RangeError("响应正文不是合法的 UTF-8");
  }
  return { status: statusFromByte(bytes[0]), text };
}

/**
 * 从输出分页里挑出本次请求的回执。
 *
 * 轮询模型是「先记 baseline，再下发」，因此只认 id 严格大于 baseline 的行；
 * 同一命令号可能有多条历史回执，取最后一条（最新）。
 *
 * @param entries 本次拉取到的输出条目（按入库顺序）
 * @param baselineId 下发前看到的最后一行 id；没有历史时传 0
 * @returns 命中的最新回执；尚未到达时返回 null
 */
export function pickClipboardResponse(
  entries: readonly AgentOutputEntry[],
  baselineId: number,
): AgentOutputEntry | null {
  let hit: AgentOutputEntry | null = null;
  for (const entry of entries) {
    if (entry.command_id !== CLIPBOARD_COMMAND_ID_NUM) continue;
    if (entry.id <= baselineId) continue;
    hit = entry;
  }
  return hit;
}