//! loot base64 解码单测：空串、缺 padding、空白、脏字符、中文往返、随机对拍。
//! 运行：node --experimental-strip-types --test src/pages/loot/decode.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { base64ToBytes } from "./decode.ts";

/** Node 运行时提供的 Buffer；项目未引入 @types/node，这里只声明测试用到的表面。 */
declare const Buffer: {
  from(input: string | Uint8Array, encoding?: string): Uint8Array & { toString(encoding?: string): string };
};

/** 与 Node 自带解码器对拍，避免手写期望值写错。 */
function expectSameAsBuffer(input: string): void {
  assert.deepEqual(base64ToBytes(input), new Uint8Array(Buffer.from(input, "base64")));
}

test("空串返回空数组", () => {
  assert.equal(base64ToBytes("").length, 0);
});

test("只有 padding 的输入返回空数组", () => {
  assert.equal(base64ToBytes("====").length, 0);
});

test("标准带 padding 的输入与 Buffer 一致", () => {
  expectSameAsBuffer("aGVsbG8=");
});

test("缺失 padding 的输入与 Buffer 一致", () => {
  expectSameAsBuffer("aGVsbG8");
});

test("含空格与换行的分块输入被清洗", () => {
  expectSameAsBuffer("aGVs\n bG8g\n d29y bGQ=");
});

test("字母表外的脏字符被跳过", () => {
  expectSameAsBuffer("aG!Vs*bG8#");
});

test("padding 之后的字符不再读取", () => {
  assert.deepEqual(base64ToBytes("aGVsbG8=garbage"), base64ToBytes("aGVsbG8="));
});

test("中文 UTF-8 往返", () => {
  const source = "冷咖啡：抓取结果 12 条";
  const encoded = Buffer.from(source, "utf8").toString("base64");
  const decoded = Buffer.from(base64ToBytes(encoded)).toString("utf8");
  assert.equal(decoded, source);
});

test("随机字节对拍 64 次", () => {
  for (let round = 0; round < 64; round += 1) {
    const length = round % 17;
    const raw = new Uint8Array(length);
    for (let index = 0; index < length; index += 1) {
      raw[index] = (round * 31 + index * 17) & 0xff;
    }
    const encoded = Buffer.from(raw).toString("base64");
    assert.deepEqual(base64ToBytes(encoded), new Uint8Array(raw));
  }
});
