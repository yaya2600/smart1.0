// 斜杠命令匹配的单测。
//
// 命令面板由草稿实时驱动，误判的表现是「正文里的斜杠弹出菜单」
// 或「输入命令却什么都不出现」；两种都只靠手测很难覆盖全部边界。

import assert from "node:assert/strict";
import { test } from "node:test";
import { CHAT_COMMANDS, commandQuery, matchCommands } from "../pages/ai/chat/composerCommands.ts";

test("非命令态返回 null：空串、带空格、多行", () => {
  assert.equal(commandQuery(""), null);
  assert.equal(commandQuery("看看这台主机"), null);
  assert.equal(commandQuery("/a b"), null);
  assert.equal(commandQuery("/new\n继续"), null);
});

test("单独一个斜杠进入命令态但查询为空", () => {
  assert.equal(commandQuery("/"), "");
  assert.equal(commandQuery("/   "), "");
});

test("命令词取小写并去掉首尾空白", () => {
  assert.equal(commandQuery("/ne"), "ne");
  assert.equal(commandQuery("/NEW"), "new");
  assert.equal(commandQuery("/  re  "), "re");
});

test("前缀优先于包含，未知前缀返回空数组", () => {
  assert.deepEqual(
    matchCommands("r").map((command) => command.keyword),
    ["retry", "clear"],
  );
  assert.deepEqual(matchCommands("zzz"), []);
});

test("空查询返回全部命令，顺序与定义一致", () => {
  assert.deepEqual(
    matchCommands("").map((command) => command.keyword),
    CHAT_COMMANDS.map((command) => command.keyword),
  );
});
