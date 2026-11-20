// 载荷命令封装的单元测试：锁定 Tauri 形参命名与返回结构校验。
//
// 重点在两类无法靠类型检查发现的坑：
// 1. `amsi_etw` 是 dispatch 的 snake_case 键，Tauri 形参必须是 `amsiEtw`，
//    名字写错时 Rust 侧只会当成字段缺失，构建静默回落到默认绕过模式；
// 2. 命令返回的是 `{ job_id }` 这类信封：前端若把整个对象当字符串用，
//    界面会显示 "[object Object]"。
//
// 运行：node --experimental-strip-types --test src/lib/payloadActions.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  getPayloadCapabilities,
  submitPayloadBuild,
  type PayloadGateway,
} from "./payloadActions.ts";

/** 记录调用参数的假网关。 */
interface FakeGateway {
  /** 可注入的命令实现集合 */
  gateway: PayloadGateway;
  /** payloadBuild 收到的参数 */
  buildCalls: Record<string, unknown>[];
}

/** 造一个假网关；返回值由用例按需覆盖。 */
function makeFakeGateway(): FakeGateway {
  const buildCalls: Record<string, unknown>[] = [];
  return {
    buildCalls,
    gateway: {
      list: async () => [],
      build: async (params) => {
        buildCalls.push(params);
        return { job_id: "job-1" };
      },
      job: async () => ({}),
      capabilities: async () => ({ phantom_buildable: true, platform: "linux" }),
      remove: async () => null,
      download: async () => "/tmp/phantom.elf",
    },
  };
}

test("submitPayloadBuild 把 amsi_etw 折成 Tauri 形参 amsiEtw", async () => {
  const fake = makeFakeGateway();
  const jobId = await submitPayloadBuild(
    {
      listener: "default",
      arch: "x64",
      format: "elf",
      agent: "phantom",
      sleep: 5,
      amsi_etw: "patch",
    },
    fake.gateway,
  );
  assert.equal(jobId, "job-1");
  const sent = fake.buildCalls[0];
  assert.equal(sent.amsiEtw, "patch");
  assert.equal("amsi_etw" in sent, false);
  assert.equal(sent.sleep, 5);
  assert.equal(sent.listener, "default");
});

test("submitPayloadBuild 未填可选字段时不发送该键", async () => {
  const fake = makeFakeGateway();
  await submitPayloadBuild({ listener: "default", arch: "x86", format: "exe", agent: "demon" }, fake.gateway);
  const sent = fake.buildCalls[0];
  assert.equal("sleep" in sent, false);
  assert.equal("amsiEtw" in sent, false);
  assert.equal("amsi_etw" in sent, false);
});

test("submitPayloadBuild 对缺失 job_id 的返回抛错", async () => {
  const fake = makeFakeGateway();
  fake.gateway.build = async () => ({});
  await assert.rejects(
    () =>
      submitPayloadBuild({ listener: "default", arch: "x64", format: "exe", agent: "demon" }, fake.gateway),
    /未返回 job_id/,
  );
});


test("getPayloadCapabilities 校验 phantom_buildable 为布尔值", async () => {
  const fake = makeFakeGateway();
  const caps = await getPayloadCapabilities(fake.gateway);
  assert.equal(caps.phantom_buildable, true);
  assert.equal(caps.platform, "linux");

  fake.gateway.capabilities = async () => ({ platform: "windows" });
  await assert.rejects(() => getPayloadCapabilities(fake.gateway), /缺少 phantom_buildable/);
});
