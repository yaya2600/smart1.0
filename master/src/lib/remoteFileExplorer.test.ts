import assert from "node:assert/strict";
import test from "node:test";
import {
  EXPLORER_EMPTY_CELL,
  buildPathCrumbs,
  formatExplorerModified,
  sortAndFilterFileEntries,
  type RemoteFileEntry,
} from "./remoteFileExplorer.ts";

test("buildPathCrumbs 同时支持 POSIX 与 Windows 盘符路径", () => {
  assert.deepEqual(buildPathCrumbs("/var/log/nginx"), [
    { label: "/", path: "/" },
    { label: "var", path: "/var" },
    { label: "log", path: "/var/log" },
    { label: "nginx", path: "/var/log/nginx" },
  ]);

  assert.deepEqual(buildPathCrumbs("c:\\Users\\Admin\\Desktop"), [
    { label: "C:\\", path: "C:\\" },
    { label: "Users", path: "C:\\Users" },
    { label: "Admin", path: "C:\\Users\\Admin" },
    { label: "Desktop", path: "C:\\Users\\Admin\\Desktop" },
  ]);

  assert.deepEqual(buildPathCrumbs(""), []);
});

test("sortAndFilterFileEntries 始终目录优先并支持按大小与关键字过滤", () => {
  const entries: RemoteFileEntry[] = [
    { id: "1", name: "b.txt", path: "/b.txt", isDir: false, size: 100, modifiedUnixMs: 2000 },
    { id: "2", name: "alpha", path: "/alpha", isDir: true, size: 0, modifiedUnixMs: 1000 },
    { id: "3", name: "a.txt", path: "/a.txt", isDir: false, size: 500, modifiedUnixMs: 3000 },
    { id: "4", name: "zeta", path: "/zeta", isDir: true, size: 0, modifiedUnixMs: 4000 },
  ];

  const bySizeDesc = sortAndFilterFileEntries(entries, "", "size", "desc");
  assert.deepEqual(
    bySizeDesc.map((e) => e.name),
    ["zeta", "alpha", "a.txt", "b.txt"],
  );

  const filtered = sortAndFilterFileEntries(entries, "A", "name", "asc");
  assert.deepEqual(
    filtered.map((e) => e.name),
    ["alpha", "zeta", "a.txt"],
  );
});

test("formatExplorerModified 优先展示文本，无效时间戳回落占位符", () => {
  assert.equal(formatExplorerModified(0, "2026-11-30 12:00"), "2026-11-30 12:00");
  assert.equal(formatExplorerModified(0), EXPLORER_EMPTY_CELL);
  assert.equal(formatExplorerModified(undefined), EXPLORER_EMPTY_CELL);
});
