import test from "node:test";
import assert from "node:assert/strict";
import { parsePayloadBuildEvent, shouldRefreshPayloadList } from "./payloadEvent.ts";

test("parsePayloadBuildEvent parses Gate BuildPayloadMessage envelope", () => {
  const parsed = parsePayloadBuildEvent({
    Head: { Event: 5, User: "payload", Time: "1700000000", OneTime: "" },
    Body: { SubEvent: 2, Info: { MessageType: "done", Message: "job-42" } },
  });
  assert.deepEqual(parsed, { status: "done", jobId: "job-42" });
  assert.equal(shouldRefreshPayloadList(parsed!), true);
});

test("parsePayloadBuildEvent ignores non-Gate events and malformed payloads", () => {
  assert.equal(parsePayloadBuildEvent(null), null);
  assert.equal(parsePayloadBuildEvent({ type: "AgentResponse", task_id: "1" }), null);
  assert.equal(
    parsePayloadBuildEvent({
      Head: { Event: 7 },
      Body: { SubEvent: 1, Info: { MessageType: "done", Message: "job-1" } },
    }),
    null,
  );
  assert.equal(
    parsePayloadBuildEvent({
      Head: { Event: 5 },
      Body: { SubEvent: 2, Info: { MessageType: "running", Message: "" } },
    }),
    null,
  );
});

test("shouldRefreshPayloadList only refreshes on list-mutating statuses", () => {
  assert.equal(shouldRefreshPayloadList({ status: "running", jobId: "1" }), false);
  assert.equal(shouldRefreshPayloadList({ status: "error", jobId: "1" }), false);
  assert.equal(shouldRefreshPayloadList({ status: "done", jobId: "1" }), true);
  assert.equal(shouldRefreshPayloadList({ status: "imported", jobId: "1" }), true);
  assert.equal(shouldRefreshPayloadList({ status: "deleted", jobId: "1" }), true);
});
