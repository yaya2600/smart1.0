import test from "node:test";
import assert from "node:assert/strict";

import { safeMarkdownImageSrc, safeMarkdownLinkHref } from "./markdownUrls.ts";

test("链接只放行 http/https/mailto 与相对路径", () => {
  assert.equal(safeMarkdownLinkHref("https://example.com/a?b=1"), "https://example.com/a?b=1");
  assert.equal(safeMarkdownLinkHref(" http://example.com "), "http://example.com");
  assert.equal(safeMarkdownLinkHref("mailto:ops@example.com"), "mailto:ops@example.com");
  assert.equal(safeMarkdownLinkHref("/settings?tab=model"), "/settings?tab=model");
  assert.equal(safeMarkdownLinkHref("#section"), "#section");
});

test("危险或系统自定义协议链接一律拒绝", () => {
  for (const href of [
    "javascript:alert(1)",
    " java\tscript:alert(1)",
    "vbscript:msgbox(1)",
    "file:///C:/Windows/win.ini",
    "ms-msdt:/id PCWDiagnostic",
    "data:text/html,<script>alert(1)</script>",
    "",
    undefined,
  ]) {
    assert.equal(safeMarkdownLinkHref(href), undefined, `应拒绝：${String(href)}`);
  }
});

test("图片只放行 http/https 与安全位图 data URL", () => {
  assert.equal(safeMarkdownImageSrc("https://example.com/a.png"), "https://example.com/a.png");
  assert.equal(
    safeMarkdownImageSrc("data:image/png;base64,AAAA"),
    "data:image/png;base64,AAAA",
  );
  for (const src of [
    "data:image/svg+xml;base64,PHN2Zz4=",
    "data:text/html;base64,AAAA",
    "javascript:alert(1)",
    "file:///C:/a.png",
    "",
    undefined,
  ]) {
    assert.equal(safeMarkdownImageSrc(src), undefined, `应拒绝：${String(src)}`);
  }
});
