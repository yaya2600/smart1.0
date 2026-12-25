//! `listenerFormat.ts` 的 TLS 证书徽标格式化单测。
import assert from "node:assert/strict";
import test from "node:test";
import { bindAddress, tlsCertBadge } from "./listenerFormat.ts";
import type { ApiListenerSummary } from "./listenerTypes.ts";

function makeHttpsListener(daysRemaining: number, source: "self_signed" | "custom"): ApiListenerSummary {
  return {
    name: "https-443",
    protocol: "http",
    state: { status: "Running", last_error: null },
    config: { protocol: "http", config: { secure: true } },
    tls_cert: {
      source,
      cert_path: "C:/certs/https-443.crt",
      subject: "CN=127.0.0.1",
      issuer: source === "self_signed" ? "CN=127.0.0.1" : "CN=Let's Encrypt",
      self_signed: source === "self_signed",
      not_before: "2026-01-01T00:00:00Z",
      not_after: "2027-01-01T00:00:00Z",
      days_remaining: daysRemaining,
      sha256_fingerprint: "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99",
      sans: ["127.0.0.1", "localhost"],
    },
  };
}

test("tlsCertBadge：明文 HTTP 返回 null", () => {
  const plain: ApiListenerSummary = {
    name: "http-80",
    protocol: "http",
    state: { status: "Running", last_error: null },
    config: { protocol: "http", config: { secure: false } },
  };
  assert.equal(tlsCertBadge(plain), null);
});

test("tlsCertBadge：自签有效证书返回 ok，临期(≤30天)返回 warn，过期(≤0天)返回 danger", () => {
  const ok = tlsCertBadge(makeHttpsListener(85, "self_signed"));
  if (!ok) throw new Error("expected ok badge");
  assert.equal(ok.sourceLabel, "自签");
  assert.equal(ok.expiryLabel, "剩 85 天");
  assert.equal(ok.tone, "ok");
  assert.equal(ok.fingerprint, "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99");

  const warn = tlsCertBadge(makeHttpsListener(15, "custom"));
  if (!warn) throw new Error("expected warn badge");
  assert.equal(warn.sourceLabel, "自定义");
  assert.equal(warn.expiryLabel, "剩 15 天");
  assert.equal(warn.tone, "warn");

  const danger = tlsCertBadge(makeHttpsListener(0, "custom"));
  if (!danger) throw new Error("expected danger badge");
  assert.equal(danger.expiryLabel, "已过期");
  assert.equal(danger.tone, "danger");
});


test("bindAddress：IPv6 host_bind 自动补方括号", () => {
  const make = (hostBind: string): ApiListenerSummary => ({
    name: "ipv6",
    protocol: "http",
    state: { status: "Running", last_error: null },
    config: { protocol: "http", config: { host_bind: hostBind, port_bind: 19200 } },
  });
  assert.equal(bindAddress(make("::")), "[::]:19200");
  assert.equal(bindAddress(make("[::1]")), "[::1]:19200");
  assert.equal(bindAddress(make("0.0.0.0")), "0.0.0.0:19200");
});
