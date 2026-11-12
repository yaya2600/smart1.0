// 会话图谱布局的单元测试：验证三列坐标、连线数量与离线虚线判定。
import assert from "node:assert/strict";
import { test } from "node:test";
import { GRAPH_COLUMN_X, layoutGraph } from "./graphLayout.ts";

test("空数据时只保留 teamserver 节点", () => {
  const layout = layoutGraph({ listeners: [], agents: [] });
  assert.equal(layout.nodes.length, 1);
  assert.equal(layout.nodes[0].kind, "server");
  assert.equal(layout.edges.length, 0);
  assert.equal(layout.height, 360);
});

test("监听器与 agent 数量决定连线数量", () => {
  const layout = layoutGraph({
    listeners: [
      { name: "https-a", running: true },
      { name: "http-b", running: false },
    ],
    agents: [
      { id: "00000001", host: "WIN-A", listener: "https-a", online: true },
      { id: "00000002", host: "WIN-B", listener: "https-a", online: false },
      { id: "00000003", host: "UBUNTU", listener: "http-b", online: true },
    ],
  });
  // 2 个监听器 + 1 个 server + 3 个 agent
  assert.equal(layout.nodes.length, 6);
  // 2 条监听器入线 + 3 条 agent 出线
  assert.equal(layout.edges.length, 5);
});

test("停止的监听器与离线 agent 使用离线连线", () => {
  const layout = layoutGraph({
    listeners: [
      { name: "on", running: true },
      { name: "off", running: false },
    ],
    agents: [{ id: "0000000A", host: "WIN", listener: "off", online: false }],
  });
  const listenerEdges = layout.edges.filter((edge) => edge.kind === "listener-server");
  assert.equal(listenerEdges.find((edge) => edge.from === "listener:on")?.online, true);
  assert.equal(listenerEdges.find((edge) => edge.from === "listener:off")?.online, false);
  const agentEdge = layout.edges.find((edge) => edge.kind === "server-agent");
  assert.equal(agentEdge?.online, false);
});

test("同列节点共享横坐标且纵坐标互不重叠", () => {
  const layout = layoutGraph({
    listeners: [
      { name: "l1", running: true },
      { name: "l2", running: true },
      { name: "l3", running: true },
    ],
    agents: [
      { id: "01", host: "A", listener: "l1", online: true },
      { id: "02", host: "B", listener: "l1", online: true },
    ],
  });
  const listeners = layout.nodes.filter((node) => node.kind === "listener");
  const agents = layout.nodes.filter((node) => node.kind === "agent");
  for (const node of listeners) assert.equal(node.x, GRAPH_COLUMN_X.listener);
  for (const node of agents) assert.equal(node.x, GRAPH_COLUMN_X.agent);
  for (let index = 1; index < listeners.length; index += 1) {
    assert.ok(listeners[index].y - listeners[index - 1].y >= 78);
  }
  for (let index = 1; index < agents.length; index += 1) {
    assert.ok(agents[index].y - agents[index - 1].y >= 78);
  }
});