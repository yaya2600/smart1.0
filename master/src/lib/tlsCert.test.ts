// TLS 证书弹窗校验的单测：只覆盖格式层的确定性规则。
import assert from "node:assert/strict";
import { test } from "node:test";
import { validateTlsCert } from "./tlsCert.ts";

const CERT = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
const KEY = "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----";

test("合法证书与私钥通过校验", () => {
  assert.deepEqual(validateTlsCert(CERT, KEY), { ok: true });
});

test("空证书被拦截", () => {
  const result = validateTlsCert("", KEY);
  assert.equal(result.ok, false);
  if (!result.ok) assert.equal(result.field, "cert");
});

test("缺少 CERTIFICATE 段被拦截", () => {
  const result = validateTlsCert("not a cert", KEY);
  assert.equal(result.ok, false);
  if (!result.ok) assert.equal(result.field, "cert");
});

test("空私钥被拦截", () => {
  const result = validateTlsCert(CERT, "");
  assert.equal(result.ok, false);
  if (!result.ok) assert.equal(result.field, "key");
});

test("私钥缺少结束行被拦截", () => {
  const result = validateTlsCert(CERT, "-----BEGIN PRIVATE KEY-----\nMIIE");
  assert.equal(result.ok, false);
  if (!result.ok) assert.equal(result.field, "key");
});
