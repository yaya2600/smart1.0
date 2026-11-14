// 载荷命令封装的单元测试：锁定 Tauri 形参命名与返回结构校验。
//
// 重点在两类无法靠类型检查发现的坑：
// 1. `amsi_etw` 是 dispatch 的 snake_case 键，Tauri 形参必须是 `amsiEtw`，
//    名字写错时 Rust 侧只会当成字段缺失，构建静默回落到默认绕过模式；
// 2. 命令返回的是 `{ job_id }` / `{ script, filename }` / `{ payload_id }`
//    这类信封，前端若把整个对象当字符串用，界面会显示 "[object Object]"。
//
// 运行：node --experimental-strip-types --test src/lib/payloadActions.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  getPayloadCapabilities,
  getPhantomBuildScript,
  importPayload,
  saveBuildScript,
  submitPayloadBuild,
  type PayloadGateway,
} from "./payloadActions.ts";

/** 记录调用参数的假网关。 */
interface FakeGateway {
  /** 可注入的命令实现集合 */
  gateway: PayloadGateway;
  /** payloadBuild 收到的参数 */
  buildCalls: Record<string, unknown>[];
  /** payloadImport 收到的参数 */
  importCalls: Record<string, unknown>[];
  /** payloadBuildScript 收到的监听器名 */
  scriptCalls: string[];
  /** payloadSaveBuildScript 收到的落盘参数 */
  saveCalls: { filename: string; content: string }[];
}

/** 造一个假网关；返回值由用例按需覆盖。 */
function makeFakeGateway(): FakeGateway {
  const buildCalls: Record<string, unknown>[] = [];
  const importCalls: Record<string, unknown>[] = [];
  const scriptCalls: string[] = [];
  const saveCalls: { filename: string; content: string }[] = [];
  return {
    buildCalls,
    importCalls,
    scriptCalls,
    saveCalls,
    gateway: {
      list: async () => [],
      build: async (params) => {
        buildCalls.push(params);
        return { job_id: "job-1" };
      },
      job: async () => ({}),
      capabilities: async () => ({ phantom_buildable: true, platform: "linux" }),
      import: async (params) => {
        importCalls.push(params);
        return { payload_id: "payload-1", name: "phantom.elf", size_bytes: 1024 };
      },
      buildScript: async (listener) => {
        scriptCalls.push(listener);
        return { script: "#!/bin/sh\n", filename: "build-phantom.sh" };
      },
      remove: async () => null,
      download: async () => "/tmp/phantom.elf",
      saveBuildScript: async (filename, content) => {
        saveCalls.push({ filename, content });
        return "/tmp/" + filename;
      },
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
  await submitPayloadBuild(
    { listener: "default", arch: "x86", format: "exe", agent: "demon" },
    fake.gateway,
  );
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
      submitPayloadBuild(
        { listener: "default", arch: "x64", format: "exe", agent: "demon" },
        fake.gateway,
      ),
    /未返回 job_id/,
  );
});

test("importPayload 送出 artifactBase64 并校验 payload_id", async () => {
  const fake = makeFakeGateway();
  const result = await importPayload(
    { listener: "default", name: "phantom.elf", artifact_base64: "AAEC" },
    fake.gateway,
  );
  assert.equal(result.payload_id, "payload-1");
  assert.deepEqual(fake.importCalls[0], {
    listener: "default",
    name: "phantom.elf",
    artifactBase64: "AAEC",
  });
  assert.equal("artifact_base64" in fake.importCalls[0], false);
});

test("importPayload 对缺失 payload_id 的返回抛错", async () => {
  const fake = makeFakeGateway();
  fake.gateway.import = async () => ({ name: "phantom.elf" });
  await assert.rejects(
    () =>
      importPayload(
        { listener: "default", name: "phantom.elf", artifact_base64: "AAEC" },
        fake.gateway,
      ),
    /未返回 payload_id/,
  );
});

test("getPhantomBuildScript 只取信封中的 script 正文", async () => {
  const fake = makeFakeGateway();
  const script = await getPhantomBuildScript("default", fake.gateway);
  assert.equal(script, "#!/bin/sh\n");
  assert.deepEqual(fake.scriptCalls, ["default"]);
});

test("saveBuildScript 透传文件名与正文并返回落盘路径", async () => {
  const fake = makeFakeGateway();
  const path = await saveBuildScript("build-phantom.sh", "#!/bin/sh\n", fake.gateway);
  assert.equal(path, "/tmp/build-phantom.sh");
  assert.deepEqual(fake.saveCalls, [{ filename: "build-phantom.sh", content: "#!/bin/sh\n" }]);
});

test("getPhantomBuildScript 对空脚本抛错", async () => {
  const fake = makeFakeGateway();
  fake.gateway.buildScript = async () => ({ script: "", filename: "x.sh" });
  await assert.rejects(
    () => getPhantomBuildScript("default", fake.gateway),
    /未返回内容/,
  );
});

test("getPayloadCapabilities 校验 phantom_buildable 为布尔值", async () => {
  const fake = makeFakeGateway();
  const caps = await getPayloadCapabilities(fake.gateway);
  assert.equal(caps.phantom_buildable, true);
  assert.equal(caps.platform, "linux");

  fake.gateway.capabilities = async () => ({ platform: "windows" });
  await assert.rejects(
    () => getPayloadCapabilities(fake.gateway),
    /缺少 phantom_buildable/,
  );
});
