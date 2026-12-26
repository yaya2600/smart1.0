//! 统一双栏文件浏览器条目视图访问器单测：锁定两端的大小 / 时间展示口径。
//! 运行：node --experimental-strip-types --test src/pages/files/unified/entryView.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import type { SftpEntry } from "../../../lib/sftpApi.ts";
import type { LocalEntry, RemoteEntry } from "../types.ts";
import { LOCAL_ENTRY_VIEW, SFTP_ENTRY_VIEW, createAgentRemoteView, formatShortTime } from "./entryView.ts";

test("LOCAL_ENTRY_VIEW 展示本地大小与修改时间", () => {
  const dir: LocalEntry = {
    name: "docs",
    path: "D:/work/docs",
    isDir: true,
    size: 0,
    modifiedMs: null,
  };
  const file: LocalEntry = {
    name: "a.txt",
    path: "D:/work/a.txt",
    isDir: false,
    size: 2048,
    modifiedMs: 1_700_000_000_000,
  };
  assert.equal(LOCAL_ENTRY_VIEW.key(dir), "D:/work/docs");
  assert.equal(LOCAL_ENTRY_VIEW.path(file), "D:/work/a.txt");
  assert.equal(LOCAL_ENTRY_VIEW.sizeText(dir), "—");
  assert.equal(LOCAL_ENTRY_VIEW.sizeText(file), "2.0 KB");
  assert.equal(LOCAL_ENTRY_VIEW.modified(dir), 0);
  assert.equal(LOCAL_ENTRY_VIEW.modifiedText(dir), "—");
  assert.equal(LOCAL_ENTRY_VIEW.modified(file), 1_700_000_000_000);
});

test("createAgentRemoteView 拼接路径并解析文本表格里的大小与时间", () => {
  const view = createAgentRemoteView("C:\\Users\\demo");
  const dir: RemoteEntry = {
    name: "Docs",
    isDir: true,
    size: "",
    modified: "12/26/2026 10:30",
  };
  const file: RemoteEntry = {
    name: "report.pdf",
    isDir: false,
    size: "1,234",
    modified: "12/26/2026 10:30",
  };
  assert.equal(view.key(file), "report.pdf");
  assert.equal(view.path(file), "C:\\Users\\demo\\report.pdf");
  assert.equal(view.sizeText(dir), "—");
  assert.equal(view.sizeText(file), "1.2 KB");
  assert.equal(view.size(file), 1234);
  assert.ok(view.modified(file) > 0);
  assert.equal(view.modifiedText(dir), "12/26/2026 10:30");

  const emptyView = createAgentRemoteView("");
  assert.equal(emptyView.path(file), "report.pdf");

  const zeroFile: RemoteEntry = {
    name: "empty.txt",
    isDir: false,
    size: "",
    modified: "",
  };
  assert.equal(view.sizeText(zeroFile), "0 B");
  assert.equal(view.modifiedText(zeroFile), "—");
});

test("SFTP_ENTRY_VIEW 直接使用条目路径、字节数与毫秒时间", () => {
  const file: SftpEntry = {
    name: "notes.txt",
    path: "/home/kali/notes.txt",
    isDir: false,
    size: 1024,
    modifiedUnixMs: 1_700_000_000_000,
  };
  assert.equal(SFTP_ENTRY_VIEW.key(file), "/home/kali/notes.txt");
  assert.equal(SFTP_ENTRY_VIEW.path(file), "/home/kali/notes.txt");
  assert.equal(SFTP_ENTRY_VIEW.size(file), 1024);
  assert.equal(SFTP_ENTRY_VIEW.sizeText(file), "1.0 KB");
  assert.equal(SFTP_ENTRY_VIEW.modified(file), 1_700_000_000_000);
  assert.notEqual(SFTP_ENTRY_VIEW.modifiedText(file), "—");
  assert.equal(formatShortTime(0), "—");
  assert.equal(formatShortTime(null), "—");
});
