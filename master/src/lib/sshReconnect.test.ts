import assert from "node:assert/strict";
import test from "node:test";
import type { RemoteTarget } from "./remoteApi.ts";
import {
  buildReconnectCarryover,
  findReconnectTarget,
  sshReconnectKey,
  stashSshScrollback,
  takeSshScrollback,
} from "./sshReconnect.ts";

function makeTarget(partial: Partial<RemoteTarget> & Pick<RemoteTarget, "id" | "host" | "port">): RemoteTarget {
  return {
    protocol: "ssh",
    username: "root",
    title: "",
    credentialRef: "ref",
    createdAtMs: 0,
    updatedAtMs: 0,
    lastUsedAtMs: null,
    ...partial,
  };
}

test("findReconnectTarget 按协议/主机/端口匹配并优先命中同标题账号", () => {
  const targets: RemoteTarget[] = [
    makeTarget({ id: 1, host: "10.0.0.8", port: 22, username: "deploy", title: "deploy@10.0.0.8" }),
    makeTarget({ id: 2, host: "10.0.0.8", port: 22, username: "root", title: "root@10.0.0.8" }),
    makeTarget({ id: 3, host: "10.0.0.8", port: 3389, protocol: "rdp", title: "win" }),
  ];
  const hit = findReconnectTarget(
    { protocol: "ssh", host: "10.0.0.8", port: 22, title: "root@10.0.0.8" },
    targets,
  );
  assert.equal(hit?.id, 2);

  // 忽略主机名大小写，且不跨端口错配。
  const miss = findReconnectTarget(
    { protocol: "ssh", host: "10.0.0.8", port: 2222, title: "" },
    targets,
  );
  assert.equal(miss, null);
});

test("buildReconnectCarryover 剥离尾空行并附加分隔线；空缓冲返回空串", () => {
  assert.equal(buildReconnectCarryover(["", "   "]), "");
  const out = buildReconnectCarryover(["root@box:~# ls", "file.txt", "", ""]);
  assert.ok(out.startsWith("root@box:~# ls\r\nfile.txt\r\n"));
  assert.ok(out.includes("已重新连接"));
});

test("stashSshScrollback / takeSshScrollback 一次性消费且忽略主机大小写", () => {
  const key = sshReconnectKey("Host.Local", 22);
  assert.equal(key, "host.local:22");
  stashSshScrollback(key, "old output\r\n");
  assert.equal(takeSshScrollback(key), "old output\r\n");
  assert.equal(takeSshScrollback(key), null);
});
