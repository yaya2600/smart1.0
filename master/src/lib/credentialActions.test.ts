// 凭证命令封装的单元测试：锁定参数组装、端口校验与错误文案。
//
// 这些行为无法靠类型检查发现：空白过滤器如果落键，dispatch 的 LIKE 条件
// 会把列表收窄成全空；端口以字符串送出会被 Tauri 反序列化直接拒绝；
// 错误码大小写写错，界面就只剩一串原文。
//
// 运行：node --experimental-strip-types --test src/lib/credentialActions.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  credentialErrorMessage,
  fetchCredentials,
  importCredential,
  parsePort,
  type CredentialGateway,
} from "./credentialActions.ts";
import type { ApiCredentialPage, ApiCreatedCredential } from "./credentialTypes.ts";

/** 假网关：记录每次调用的参数对象，返回值由用例决定。 */
interface FakeGateway {
  /** 可注入的命令实现集合 */
  gateway: CredentialGateway;
  /** credentialList 收到的参数 */
  listCalls: Record<string, unknown>[];
  /** credentialCreate 收到的参数 */
  createCalls: Record<string, unknown>[];
}

/** 造一个只实现被测命令的假网关。 */
function makeFakeGateway(
  page: ApiCredentialPage,
  created: ApiCreatedCredential,
): FakeGateway {
  const listCalls: Record<string, unknown>[] = [];
  const createCalls: Record<string, unknown>[] = [];
  return {
    listCalls,
    createCalls,
    gateway: {
      list: async (params) => {
        listCalls.push(params);
        return page;
      },
      show: async () => page.items[0] ?? null,
      create: async (params) => {
        createCalls.push(params);
        return created;
      },
    },
  };
}

/** 一页空结果，供不需要真实数据的用例复用。 */
const EMPTY_PAGE: ApiCredentialPage = { total: 0, limit: 20, offset: 0, items: [] };

/** 一条写入回执。 */
const CREATED: ApiCreatedCredential = {
  id: 7,
  agent_id: "524E5843",
  name: "svc",
  captured_at: "2026-01-01T00:00:00Z",
};

test("parsePort 空值返回 null，合法端口返回数字", () => {
  assert.equal(parsePort(""), null);
  assert.equal(parsePort("   "), null);
  assert.equal(parsePort("0"), 0);
  assert.equal(parsePort("443"), 443);
  assert.equal(parsePort("65535"), 65535);
});

/** 断言端口被拒绝，并核对统一的中文错误文案。 */
function assertPortRejected(value: string): void {
  let message: string | null = null;
  try {
    parsePort(value);
  } catch (error) {
    message = error instanceof Error ? error.message : String(error);
  }
  assert.equal(message, "端口必须是 0–65535 的整数");
}

test("parsePort 拒绝非整数与越界值", () => {
  assertPortRejected("abc");
  assertPortRejected("-1");
  assertPortRejected("65536");
  assertPortRejected("443.5");
});

test("fetchCredentials 恒发数字分页参数，空白过滤串不落键", async () => {
  const fake = makeFakeGateway(EMPTY_PAGE, CREATED);
  await fetchCredentials(
    { name: "   ", operator: "\t", limit: 20, offset: 40 },
    fake.gateway,
  );
  assert.equal(fake.listCalls.length, 1);
  assert.deepEqual(fake.listCalls[0], { limit: 20, offset: 40 });
});

test("fetchCredentials 保留非空过滤串并去掉首尾空白", async () => {
  const fake = makeFakeGateway(EMPTY_PAGE, CREATED);
  await fetchCredentials(
    { name: " admin ", operator: "alice", limit: 10, offset: 0 },
    fake.gateway,
  );
  assert.deepEqual(fake.listCalls[0], {
    name: "admin",
    operator: "alice",
    limit: 10,
    offset: 0,
  });
});

test("fetchCredentials 对格式异常的分页结果抛错", async () => {
  const fake = makeFakeGateway(EMPTY_PAGE, CREATED);
  fake.gateway.list = async () => ({ total: 0 });
  await assert.rejects(
    () => fetchCredentials({ name: "", operator: "", limit: 20, offset: 0 }, fake.gateway),
    /期望 items 数组/,
  );
});

test("importCredential 只提交填写的可选字段，端口转数字、密钥类型用 camelCase", async () => {
  const fake = makeFakeGateway(EMPTY_PAGE, CREATED);
  await importCredential(
    {
      name: " svc ",
      content: "secret",
      secretKind: "password",
      host: "10.0.0.5",
      protocol: "https",
      port: "443",
      domain: "example.com",
    },
    fake.gateway,
  );
  assert.deepEqual(fake.createCalls[0], {
    name: "svc",
    content: "secret",
    host: "10.0.0.5",
    protocol: "https",
    domain: "example.com",
    secretKind: "password",
    port: 443,
  });
  // snake_case 键只存在于 Rust 命令层，前端不能提前送出。
  assert.equal("secret_kind" in fake.createCalls[0], false);
});

test("importCredential 跳过空串可选字段与空端口", async () => {
  const fake = makeFakeGateway(EMPTY_PAGE, CREATED);
  await importCredential(
    {
      name: "svc",
      content: "secret",
      secretKind: "",
      host: "  ",
      protocol: "",
      port: "",
      domain: "",
    },
    fake.gateway,
  );
  assert.deepEqual(fake.createCalls[0], { name: "svc", content: "secret" });
});

test("credentialErrorMessage 把稳定错误码翻成中文并保留详情", () => {
  assert.equal(credentialErrorMessage(new Error("NOT_FOUND: 凭证不存在")), "凭证不存在，可能已被清理");
  assert.equal(
    credentialErrorMessage(new Error("INVALID_ARGS: name 不能为空")),
    "凭证参数无效：name 不能为空",
  );
  assert.equal(
    credentialErrorMessage(new Error("DB_ERROR: disk I/O error")),
    "数据库操作失败：disk I/O error",
  );
});

test("credentialErrorMessage 对未知错误保留原文", () => {
  assert.equal(credentialErrorMessage(new Error("连接被重置")), "连接被重置");
  assert.equal(credentialErrorMessage("plain text"), "plain text");
});

