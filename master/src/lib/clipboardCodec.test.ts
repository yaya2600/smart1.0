//! 2610 剪切板字节层与回执筛选的单元测试。
//!
//! 线上布局由 Rust `common/src/clipboard/codec.rs` 严格解析，
//! 所以这里逐字节断言，而不是只验长度：多写一个字段前端不会报错，
//! 但 agent 会把整包判成非法载荷。
//!
//! 运行：node --experimental-strip-types --test src/lib/clipboardCodec.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  CLIPBOARD_COMMAND_ID,
  CLIPBOARD_COMMAND_ID_NUM,
  CLIPBOARD_MAX_BYTES,
  CLIPBOARD_OP_GET,
  CLIPBOARD_OP_SET,
  CLIPBOARD_STATUS_FAILED,
  CLIPBOARD_STATUS_OK,
  CLIPBOARD_STATUS_TOO_LARGE,
  CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM,
  decodeClipboardResponse,
  encodeClipboardRequest,
  pickClipboardResponse,
} from "./clipboardCodec.ts";
import type { AgentOutputEntry } from "./agentTypes.ts";

/** 把字节数组转成小写十六进制，断言失败时人眼可读。 */
function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(" ");
}

/** 按协议拼一条响应：`[status][len u32 BE][正文]`。 */
function response(status: number, text: string): Uint8Array {
  const body = new TextEncoder().encode(text);
  const out = new Uint8Array(5 + body.length);
  out[0] = status;
  out[1] = (body.length >>> 24) & 0xff;
  out[2] = (body.length >>> 16) & 0xff;
  out[3] = (body.length >>> 8) & 0xff;
  out[4] = body.length & 0xff;
  out.set(body, 5);
  return out;
}

/** 造一条输出回执行，只关心筛选会用到的字段。 */
function entry(id: number, commandId: number, output = ""): AgentOutputEntry {
  return {
    id,
    task_id: null,
    command_id: commandId,
    request_id: id,
    response_type: "Good",
    message: "ok",
    output,
    command_line: null,
    operator: null,
    received_at: "2026-11-18T00:00:00Z",
    exit_code: null,
  };
}

test("命令号两套口径一致", () => {
  assert.equal(CLIPBOARD_COMMAND_ID, "2610");
  assert.equal(CLIPBOARD_COMMAND_ID_NUM, 2610);
});

test("Get 请求是 5 字节空体：op=0 且长度为 0", () => {
  const bytes = encodeClipboardRequest(CLIPBOARD_OP_GET);
  assert.equal(hex(bytes), "00 00 00 00 00");
});

test("Set 请求：op=1 + 大端 UTF-8 字节长度 + 正文", () => {
  const text = "剪切板";
  const bytes = encodeClipboardRequest(CLIPBOARD_OP_SET, text);
  // 中文每字 3 字节，3 个字共 9 字节 → 长度字段 00 00 00 09
  const body = new TextEncoder().encode(text);
  assert.equal(body.length, 9);
  assert.equal(bytes[0], CLIPBOARD_OP_SET);
  assert.equal(hex(bytes.subarray(0, 4)), "01 00 00 00");
  assert.equal(bytes[4], 9);
  assert.deepEqual(Array.from(bytes.subarray(5)), Array.from(body));
});

test("正好 256 KiB 可以通过，超一字节抛 RangeError", () => {
  const exact = "a".repeat(CLIPBOARD_MAX_BYTES);
  const bytes = encodeClipboardRequest(CLIPBOARD_OP_SET, exact);
  assert.equal(bytes.length, 5 + CLIPBOARD_MAX_BYTES);
  assert.throws(
    () => encodeClipboardRequest(CLIPBOARD_OP_SET, exact + "a"),
    (error: unknown) => error instanceof RangeError,
  );
});

test("Get 携带文本在发送端就被拦下", () => {
  assert.throws(
    () => encodeClipboardRequest(CLIPBOARD_OP_GET, "x"),
    (error: unknown) => error instanceof RangeError,
  );
});

test("四种状态码都能解码出正文", () => {
  const cases: Array<[number, string]> = [
    [CLIPBOARD_STATUS_OK, "ok"],
    [CLIPBOARD_STATUS_UNSUPPORTED_PLATFORM, "unsupported"],
    [CLIPBOARD_STATUS_TOO_LARGE, "too-large"],
    [CLIPBOARD_STATUS_FAILED, "failed"],
  ];
  for (const [code, status] of cases) {
    const decoded = decodeClipboardResponse(response(code, "回执正文"));
    assert.equal(decoded.status, status);
    assert.equal(decoded.text, "回执正文");
  }
});

test("空正文的成功回执也能解码", () => {
  const decoded = decodeClipboardResponse(response(CLIPBOARD_STATUS_OK, ""));
  assert.equal(decoded.status, "ok");
  assert.equal(decoded.text, "");
});

test("截断、长度不符、超上限、未知状态都要抛错", () => {
  assert.throws(() => decodeClipboardResponse(new Uint8Array([0, 0, 0])), RangeError);
  const mismatch = response(CLIPBOARD_STATUS_OK, "abc");
  mismatch[4] = 9;
  assert.throws(() => decodeClipboardResponse(mismatch), RangeError);
  const tooLarge = new Uint8Array(5);
  tooLarge[1] = 0x00;
  tooLarge[2] = 0x04;
  tooLarge[3] = 0x00;
  tooLarge[4] = 0x01;
  assert.throws(() => decodeClipboardResponse(tooLarge), RangeError);
  assert.throws(() => decodeClipboardResponse(response(9, "")), RangeError);
});

test("非法 UTF-8 正文按解码失败处理", () => {
  const bytes = new Uint8Array([CLIPBOARD_STATUS_OK, 0, 0, 0, 1, 0xff]);
  assert.throws(() => decodeClipboardResponse(bytes), RangeError);
});

test("回执筛选只认 baseline 之后的 2610，并取最新一条", () => {
  const entries = [
    entry(5, CLIPBOARD_COMMAND_ID_NUM, "旧回执"),
    entry(6, 2600, "输入回执"),
    entry(7, CLIPBOARD_COMMAND_ID_NUM, "第一次"),
    entry(9, CLIPBOARD_COMMAND_ID_NUM, "最新"),
    entry(10, 2510, "截图"),
  ];
  const hit = pickClipboardResponse(entries, 5);
  if (hit === null) {
    throw new Error("应当命中最新回执");
  }
  assert.equal(hit.id, 9);
  assert.equal(hit.output, "最新");
});

test("没有新回执时返回 null", () => {
  const entries = [entry(1, CLIPBOARD_COMMAND_ID_NUM), entry(2, 2600)];
  assert.equal(pickClipboardResponse(entries, 2), null);
  assert.equal(pickClipboardResponse([], 0), null);
});
