//! 系统信息回执解析单测：字段转换、缺失回落与非法值拒绝。
//! 运行：node --experimental-strip-types --test src/lib/systemInfoApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { EMPTY_SYSTEM_INFO, parseSystemInfo } from "./systemInfoApi.ts";

/** 构造一条字段齐全的回执，测试里按需覆盖。 */
function samplePayload(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    database_path: "data/smartlink.sqlite",
    database_size_bytes: 4096,
    loot_dir: "data/loot",
    logs_dir: "logs",
    ...overrides,
  };
}

/** 正常回执逐字段转成 camelCase，字节数原样保留。 */
test("parseSystemInfo 转换字段并保留字节数", () => {
  const info = parseSystemInfo(samplePayload());
  assert.deepEqual(info, {
    databasePath: "data/smartlink.sqlite",
    databaseSizeBytes: 4096,
    lootDir: "data/loot",
    logsDir: "logs",
  });
});

/** 服务端取不到值的字段是 null，解析后仍是 null，不能被伪造成 0 或空串。 */
test("parseSystemInfo 保留 null 并回落缺失字段", () => {
  const info = parseSystemInfo({
    database_path: null,
    database_size_bytes: null,
    loot_dir: null,
    logs_dir: null,
  });
  assert.equal(info.databasePath, null);
  assert.equal(info.databaseSizeBytes, null);
  assert.equal(info.lootDir, null);
  assert.equal(info.logsDir, null);
});

/** 类型不符的字段一律丢弃成 null：对象当路径、字符串当字节数都不接受。 */
test("parseSystemInfo 拒绝类型不符的字段", () => {
  const info = parseSystemInfo({
    database_path: { path: "x" },
    database_size_bytes: "4096",
    loot_dir: ["data/loot"],
    logs_dir: true,
  });
  assert.deepEqual(info, EMPTY_SYSTEM_INFO);
});

/** 负数字节数与浮点字节数都视为非法，回落 null；0 是合法值。 */
test("parseSystemInfo 拒绝负数与浮点字节数", () => {
  assert.equal(parseSystemInfo(samplePayload({ database_size_bytes: -1 })).databaseSizeBytes, null);
  assert.equal(parseSystemInfo(samplePayload({ database_size_bytes: 1.5 })).databaseSizeBytes, null);
  assert.equal(parseSystemInfo(samplePayload({ database_size_bytes: 0 })).databaseSizeBytes, 0);
});

/** 空白路径视为未配置：显示占位符比显示空格更好。 */
test("parseSystemInfo 把空白字符串当成空值", () => {
  const info = parseSystemInfo(samplePayload({ database_path: "   ", loot_dir: "" }));
  assert.equal(info.databasePath, null);
  assert.equal(info.lootDir, null);
});

/** 空对象与非对象输入都回落全空快照，绝不抛异常。 */
test("parseSystemInfo 对不可用回执返回全空快照", () => {
  assert.deepEqual(parseSystemInfo({}), EMPTY_SYSTEM_INFO);
  assert.deepEqual(parseSystemInfo(null), EMPTY_SYSTEM_INFO);
  assert.deepEqual(parseSystemInfo("boom"), EMPTY_SYSTEM_INFO);
});
