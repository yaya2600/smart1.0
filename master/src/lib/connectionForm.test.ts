//! 连接表单校验的单元测试：锁定「保存前必须拦下不可用配置」的规则。
//!
//! 运行：node --experimental-strip-types --test src/lib/connectionForm.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { describeProbeResult, validateConnection } from "./connectionForm.ts";

test("默认连接通过校验并去掉结尾斜杠", () => {
  const result = validateConnection({
    baseUrl: "  https://127.0.0.1:50000/  ",
    apiKey: "  changeme-api-key  ",
    certFingerprint: "",
  });
  assert.equal(result.ok, true);
  if (!result.ok) return;
  assert.equal(result.value.baseUrl, "https://127.0.0.1:50000");
  assert.equal(result.value.apiKey, "changeme-api-key");
});

test("允许反向代理子路径，且只削结尾斜杠", () => {
  const result = validateConnection({
    baseUrl: "https://example.com/c2///",
    apiKey: "key",
    certFingerprint: "",
  });
  assert.equal(result.ok, true);
  if (!result.ok) return;
  assert.equal(result.value.baseUrl, "https://example.com/c2");
});

test("缺少协议头时定位到地址字段", () => {
  const result = validateConnection({ baseUrl: "127.0.0.1:50000", apiKey: "key", certFingerprint: "" });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(result.field, "baseUrl");
  assert.match(result.error, /http:\/\/ 或 https:\/\//);
});

test("只有协议头没有主机名时报错", () => {
  const result = validateConnection({ baseUrl: "https://", apiKey: "key", certFingerprint: "" });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(result.field, "baseUrl");
  assert.match(result.error, /缺少主机名/);
});

test("查询串与锚点被拒绝", () => {
  const withQuery = validateConnection({ baseUrl: "https://host:1/?a=1", apiKey: "key", certFingerprint: "" });
  assert.equal(withQuery.ok, false);
  const withHash = validateConnection({ baseUrl: "https://host:1/#x", apiKey: "key", certFingerprint: "" });
  assert.equal(withHash.ok, false);
});

test("空 API Key 定位到密钥字段", () => {
  const result = validateConnection({ baseUrl: "https://host:1", apiKey: "   ", certFingerprint: "" });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(result.field, "apiKey");
  assert.equal(result.error, "API Key 不能为空");
});

test("证书指纹去掉冒号与空白并转小写", () => {
  const fingerprint = "C7:F7:8C:D4:22:71:4B:CA:87:70:1C:33:97:74:6F:8C:C4:8A:F7:4E:0E:46:DC:EF:B0:D5:AA:D3:8C:8A:B1:81";
  const result = validateConnection({
    baseUrl: "https://host:1",
    apiKey: "key",
    certFingerprint: `  ${fingerprint}  `,
  });
  assert.equal(result.ok, true);
  if (!result.ok) return;
  assert.equal(
    result.value.certFingerprint,
    "c7f78cd422714bca87701c3397746f8cc48af74e0e46dcefb0d5aad38c8ab181",
  );
});

test("非法证书指纹定位到指纹字段", () => {
  const result = validateConnection({
    baseUrl: "https://host:1",
    apiKey: "key",
    certFingerprint: "zz:not-a-hash",
  });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(result.field, "fingerprint");
  assert.match(result.error, /64 位十六进制/);
});

test("探测成功文案包含状态码与耗时", () => {
  assert.equal(
    describeProbeResult({ ok: true, status: 200, latencyMs: 12, message: "已连通" }),
    "已连通（HTTP 200，12 ms）",
  );
});

test("网络层失败不追加状态码，避免显示 HTTP 0", () => {
  assert.equal(
    describeProbeResult({
      ok: false,
      status: 0,
      latencyMs: 2001,
      message: "无法连接 https://127.0.0.1:50000/api/v1/health：连接被拒绝",
    }),
    "无法连接 https://127.0.0.1:50000/api/v1/health：连接被拒绝",
  );
});