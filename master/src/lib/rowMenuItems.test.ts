//! 右键菜单项映射的单元测试：锁定三种行类型的条目顺序、可用性原因与分隔线位置。
//! 运行：node --experimental-strip-types --test src/lib/rowMenuItems.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { rowMenuItems, type RowMenuAbility, type RowMenuActionId, type RowMenuItem } from "./rowMenuItems.ts";

/** 会话在线且允许卸载：Agent 行的全开能力。 */
const ONLINE: RowMenuAbility = { active: true, canUninstall: true };

/** 会话离线且不可卸载：Agent 行的休眠能力。 */
const OFFLINE: RowMenuAbility = { active: false, canUninstall: false };

/** 按 id 取菜单项；缺项直接抛错，避免断言落在 undefined 上。 */
function pick(items: RowMenuItem[], id: RowMenuActionId): RowMenuItem {
  const found = items.find((item) => item.id === id);
  if (!found) {
    throw new Error(`菜单中缺少 ${id}`);
  }
  return found;
}

/** 断言分隔线只出现在 expected 列出的条目上，其余条目都不得带分隔线。 */
function assertSeparators(items: RowMenuItem[], expected: RowMenuActionId[]): void {
  const marked = items.filter((item) => item.separator === true).map((item) => item.id);
  assert.deepEqual(marked, expected);
}

test("agent 在线：8 项，含主机详情与自启持久化，文件 / 进程 / 持久化 / 卸载可用", () => {
  const items = rowMenuItems("agent", ONLINE);
  assert.deepEqual(
    items.map((item) => item.id),
    ["detail", "terminal", "screen", "files", "process", "persist", "kill", "uninstall"],
  );
  assert.equal(items.length, 8);

  assert.equal(pick(items, "files").enabled, true);
  assert.equal(pick(items, "process").enabled, true);
  assert.equal(pick(items, "persist").enabled, true);
  assert.equal(pick(items, "uninstall").enabled, true);
  assert.equal(pick(items, "files").reason, undefined);
  assert.equal(pick(items, "process").reason, undefined);
  assert.equal(pick(items, "persist").reason, undefined);
  assert.equal(pick(items, "uninstall").reason, undefined);

  assert.equal(pick(items, "persist").label, "自启 / 持久化");
  assert.equal(pick(items, "kill").label, "结束会话");
  assert.equal(pick(items, "uninstall").label, "卸载 Agent");

  assertSeparators(items, ["kill"]);
});

test("agent 离线：文件 / 进程 / 持久化 / 卸载禁用且原因正确", () => {
  const items = rowMenuItems("agent", OFFLINE);
  assert.equal(items.length, 8);

  const files = pick(items, "files");
  assert.equal(files.enabled, false);
  assert.equal(files.reason, "会话休眠中，等待下次回连后再操作");

  const process = pick(items, "process");
  assert.equal(process.enabled, false);
  assert.equal(process.reason, "会话休眠中，等待下次回连后再操作");

  const persist = pick(items, "persist");
  assert.equal(persist.enabled, false);
  assert.equal(persist.reason, "会话休眠中，等待下次回连后再操作");

  const uninstall = pick(items, "uninstall");
  assert.equal(uninstall.enabled, false);
  assert.equal(uninstall.reason, "当前会话不可卸载");

  // 终端 / 桌面 / 结束会话不依赖在线状态。
  assert.equal(pick(items, "terminal").enabled, true);
  assert.equal(pick(items, "screen").enabled, true);
  assert.equal(pick(items, "kill").enabled, true);

  assertSeparators(items, ["kill"]);
});

test("agent 不可卸载时优先使用调用方给出的原因", () => {
  const items = rowMenuItems("agent", {
    active: true,
    canUninstall: false,
    uninstallReason: "策略禁止卸载",
  });
  const uninstall = pick(items, "uninstall");
  assert.equal(uninstall.enabled, false);
  assert.equal(uninstall.reason, "策略禁止卸载");
});

test("ssh：8 项，含主机详情，桌面 / 进程禁用且原因正确，终端 / 文件可用", () => {
  const items = rowMenuItems("ssh", { active: true, canUninstall: false });
  assert.deepEqual(
    items.map((item) => item.id),
    ["detail", "connect", "edit", "delete", "terminal", "screen", "files", "process"],
  );
  assert.equal(items.length, 8);

  assert.equal(pick(items, "terminal").enabled, true);
  assert.equal(pick(items, "files").enabled, true);

  const screen = pick(items, "screen");
  assert.equal(screen.enabled, false);
  assert.equal(screen.reason, "SSH 无桌面会话");

  const process = pick(items, "process");
  assert.equal(process.enabled, false);
  assert.equal(process.reason, "SSH 无进程列表");

  assertSeparators(items, ["terminal"]);
});

test("rdp：8 项，含主机详情，桌面可用，终端 / 文件 / 进程禁用且原因正确", () => {
  const items = rowMenuItems("rdp", { active: true, canUninstall: false });
  assert.deepEqual(
    items.map((item) => item.id),
    ["detail", "connect", "edit", "delete", "screen", "terminal", "files", "process"],
  );
  assert.equal(items.length, 8);

  assert.equal(pick(items, "screen").enabled, true);

  const terminal = pick(items, "terminal");
  assert.equal(terminal.enabled, false);
  assert.equal(terminal.reason, "RDP 无终端通道");

  const files = pick(items, "files");
  assert.equal(files.enabled, false);
  assert.equal(files.reason, "RDP 未接驱动器重定向");

  const process = pick(items, "process");
  assert.equal(process.enabled, false);
  assert.equal(process.reason, "RDP 无进程列表");

  assertSeparators(items, ["screen"]);
});

test("三种行类型的第一个菜单项都是可用的主机详情", () => {
  // 左键只做选中，详情只能从右键菜单打开，所以三类行都必须有这一项。
  const cases = [
    rowMenuItems("agent", ONLINE),
    rowMenuItems("ssh", { active: true, canUninstall: false }),
    rowMenuItems("rdp", { active: true, canUninstall: false }),
  ];
  for (const items of cases) {
    assert.equal(items[0].id, "detail");
    assert.equal(items[0].label, "主机详情");
    assert.equal(items[0].enabled, true);
    assert.equal(items[0].separator, undefined);
  }
});
