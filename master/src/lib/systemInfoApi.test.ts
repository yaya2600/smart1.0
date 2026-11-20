//! 系统信息回执解析单测：字段转换、缺失回落与非法值拒绝。
//! 运行：node --experimental-strip-types --test src/lib/systemInfoApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { EMPTY_PROFILE_SUMMARY, EMPTY_SYSTEM_INFO, parseProfileSummary, parseSystemInfo } from "./systemInfoApi.ts";

/** 构造一条字段齐全的回执，测试里按需覆盖。 */
function samplePayload(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    profile_path: "profiles/havoc.yaotl",
    database_path: "profiles/havoc.sqlite",
    database_size_bytes: 4096,
    loot_dir: "profiles/loot",
    logs_dir: "logs",
    ...overrides,
  };
}

/** 正常回执逐字段转成 camelCase，字节数原样保留。 */
test("parseSystemInfo 转换字段并保留字节数", () => {
  const info = parseSystemInfo(samplePayload());
  assert.deepEqual(info, {
    profilePath: "profiles/havoc.yaotl",
    databasePath: "profiles/havoc.sqlite",
    databaseSizeBytes: 4096,
    lootDir: "profiles/loot",
    logsDir: "logs",
  });
});

/** 服务端取不到值的字段是 null，解析后仍是 null，不能被伪造成 0 或空串。 */
test("parseSystemInfo 保留 null 并回落缺失字段", () => {
  const info = parseSystemInfo({
    profile_path: "profiles/havoc.yaotl",
    database_path: null,
    database_size_bytes: null,
    loot_dir: null,
    logs_dir: null,
  });
  assert.equal(info.profilePath, "profiles/havoc.yaotl");
  assert.equal(info.databasePath, null);
  assert.equal(info.databaseSizeBytes, null);
  assert.equal(info.lootDir, null);
  assert.equal(info.logsDir, null);
});

/** 类型不符的字段一律丢弃成 null：数字当路径、对象当字节数都不接受。 */
test("parseSystemInfo 拒绝类型不符的字段", () => {
  const info = parseSystemInfo({
    profile_path: 42,
    database_path: { path: "x" },
    database_size_bytes: "4096",
    loot_dir: ["profiles/loot"],
    logs_dir: true,
  });
  assert.deepEqual(info, EMPTY_SYSTEM_INFO);
});

/** 负数字节数与浮点字节数都视为非法，回落 null。 */
test("parseSystemInfo 拒绝负数与浮点字节数", () => {
  assert.equal(parseSystemInfo(samplePayload({ database_size_bytes: -1 })).databaseSizeBytes, null);
  assert.equal(parseSystemInfo(samplePayload({ database_size_bytes: 1.5 })).databaseSizeBytes, null);
  assert.equal(parseSystemInfo(samplePayload({ database_size_bytes: 0 })).databaseSizeBytes, 0);
});

/** 空白路径视为未配置：显示占位符比显示空格更好。 */
test("parseSystemInfo 把空白字符串当成空值", () => {
  const info = parseSystemInfo(samplePayload({ profile_path: "   ", loot_dir: "" }));
  assert.equal(info.profilePath, null);
  assert.equal(info.lootDir, null);
});

/** 空对象与非对象输入都回落全空快照，绝不抛异常。 */
test("parseSystemInfo 对不可用回执返回全空快照", () => {
  assert.deepEqual(parseSystemInfo({}), EMPTY_SYSTEM_INFO);
  assert.deepEqual(parseSystemInfo(null), EMPTY_SYSTEM_INFO);
  assert.deepEqual(parseSystemInfo("boom"), EMPTY_SYSTEM_INFO);
});

/** profile 回执构造器：只覆盖测试关心的段落，其余留空。 */
function sampleProfile(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    path: "profiles/havoc.yaotl",
    demon: {
      sleep: 5,
      jitter: 20,
      amsi_etw: "hwbp",
      injection: { spawn64: "C:\\Windows\\System32\\rundll32.exe", spawn32: null },
    },
    ai: {
      configured: true,
      default_provider: "deepseek",
      providers: [
        {
          id: "deepseek",
          label: "DeepSeek",
          kind: "openai",
          base_url: "https://api.deepseek.com/v1",
          models: ["deepseek-chat", "deepseek-reasoner"],
          default_model: "deepseek-chat",
        },
        // 缺 ID 的条目无法被界面引用，解析时必须丢弃
        { label: "没有 ID 的供应商" },
      ],
    },
    ...overrides,
  };
}

/** 完整回执逐段摊平：AMSI 档位、休眠抖动、注入落点、AI 供应商都要到位。 */
test("parseProfileSummary 摊平 profile 各段", () => {
  const summary = parseProfileSummary(sampleProfile());
  assert.equal(summary.path, "profiles/havoc.yaotl");
  assert.equal(summary.amsiEtw, "hwbp");
  assert.equal(summary.sleep, 5);
  assert.equal(summary.jitter, 20);
  assert.equal(summary.spawn64, "C:\\Windows\\System32\\rundll32.exe");
  assert.equal(summary.spawn32, null);
  assert.equal(summary.aiConfigured, true);
  assert.equal(summary.aiDefaultProvider, "deepseek");
  assert.equal(summary.aiProviders.length, 1);
  assert.deepEqual(summary.aiProviders[0], {
    id: "deepseek",
    label: "DeepSeek",
    kind: "openai",
    baseUrl: "https://api.deepseek.com/v1",
    models: ["deepseek-chat", "deepseek-reasoner"],
    defaultModel: "deepseek-chat",
  });
});

/** 没写 AmsiEtw 与 Injection 段：显示 null，不能被伪造成 none 或空串。 */
test("parseProfileSummary 对缺失段落回落 null", () => {
  const summary = parseProfileSummary({ path: "profiles/havoc.yaotl", demon: { sleep: 3 } });
  assert.equal(summary.amsiEtw, null);
  assert.equal(summary.sleep, 3);
  assert.equal(summary.jitter, null);
  assert.equal(summary.spawn64, null);
  assert.equal(summary.spawn32, null);
});

/** 未知档位原样保留，供界面把拼写错误暴露出来（后端会按 none 处理）。 */
test("parseProfileSummary 原样保留未知的 AMSI 档位", () => {
  const summary = parseProfileSummary(sampleProfile({ demon: { amsi_etw: "hwpb" } }));
  assert.equal(summary.amsiEtw, "hwpb");
});

/** Ai 段整体缺失：明确回 configured=false，供应商清单为空数组而不是 undefined。 */
test("parseProfileSummary 对缺失的 Ai 段回未配置", () => {
  const summary = parseProfileSummary({ path: "profiles/havoc.yaotl" });
  assert.equal(summary.aiConfigured, false);
  assert.equal(summary.aiDefaultProvider, null);
  assert.deepEqual(summary.aiProviders, []);
});

/** 非对象输入与空对象都回落全空快照，绝不抛异常。 */
test("parseProfileSummary 对不可用回执返回全空快照", () => {
  assert.deepEqual(parseProfileSummary({}), EMPTY_PROFILE_SUMMARY);
  assert.deepEqual(parseProfileSummary(null), EMPTY_PROFILE_SUMMARY);
  assert.deepEqual(parseProfileSummary("boom"), EMPTY_PROFILE_SUMMARY);
});
