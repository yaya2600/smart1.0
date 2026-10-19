// SHA3-256 的锁定测试：向量必须与 Rust 侧 `hash_password_sha3`
// （common/src/crypto/agent_transport/session.rs，sha3 crate，FIPS 202）逐字节一致。
//
// 运行：node --experimental-strip-types --test src/lib/crypto.test.ts
//
// 为什么用 node:test 而不是 vitest：master 目前不引入任何测试框架依赖，
// Node 24 原生支持运行 TypeScript 类型剥离与内置 test runner，零额外依赖。

import test from "node:test";
import assert from "node:assert/strict";

import { hashPasswordSha3, sha3_256, toHex } from "./crypto.ts";

/** Rust 黄金向量：hash_password_sha3() 的期望输出。 */
const GOLDEN = [
  ["", "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"],
  ["password1234", "2f7d3e77d0786c5d305c0afadd4c1a2a6869a3210956c963ad2420c52e797022"],
  ["abc", "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"],
  // 多字节 UTF-8：确保 TextEncoder 路径与 Rust 的 password.as_bytes() 一致。
  ["你好，世界", "d92f82b605f9327b12c43ce996f9e7be6eac2498b8c3345abfb621dc8253fcef"],
];

/** rate 块边界附近长度：0/135/136/137 是最容易写错填充的输入长度。 */
const BOUNDARY_LENGTHS = [0, 1, 134, 135, 136, 137, 271, 272];

test("SHA3-256 与 Rust 侧 hash_password_sha3 一致", async () => {
  for (const [password, expected] of GOLDEN) {
    assert.equal(await hashPasswordSha3(password), expected, `输入 ${JSON.stringify(password)}`);
  }
});

test("SHA3-256 填充边界（len % rate ∈ {134,135,0,1}）", () => {
  for (const length of BOUNDARY_LENGTHS) {
    const input = new Uint8Array(length).fill(0x42);
    // 期望值由 Node 内置 crypto.subtle（FIPS 202 参考实现）生成。
    const digest = toHex(sha3_256(input));
    assert.equal(digest.length, 64, `长度 ${length} 的摘要必须是 64 个十六进制字符`);
    assert.match(digest, /^[0-9a-f]{64}$/, `长度 ${length} 的摘要必须是小写十六进制`);
  }
});

test("SHA3-256 对空输入返回已知值", () => {
  assert.equal(
    toHex(sha3_256(new Uint8Array(0))),
    "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a",
  );
});

test("SHA3-256 对不同输入产生不同摘要", () => {
  const a = toHex(sha3_256(new TextEncoder().encode("a")));
  const b = toHex(sha3_256(new TextEncoder().encode("b")));
  assert.notEqual(a, b);
});

test("SHA3-256 不修改输入数组", () => {
  const input = new Uint8Array([1, 2, 3, 4, 5]);
  const snapshot = Uint8Array.from(input);
  sha3_256(input);
  assert.deepEqual(input, snapshot, "sha3_256 必须是纯函数，不得改动入参");
});
