// 载荷构建事件解析：从 `agent:event` 识别后端广播的 Gate（Event=5）状态通知。
//
// 后端在构建进入 running/done/error 或完成导入/删除时，会经 core.bus 发送
// `OperatorMessage::BuildPayloadMessage`（Event=5, SubEvent=2, Info={MessageType, Message}）。
// 前端据此即时更新构建状态与载荷列表，替代高频定时轮询。

/** 载荷域顶层事件码（对应 Rust 侧 EventCode::Gate = 5）。 */
const EVENT_CODE_GATE = 5;

/** 识别出的载荷状态通知。 */
export interface PayloadBuildEvent {
  /** 状态标签：running / done / error / imported / deleted */
  status: string;
  /** 关联的构建任务或载荷 ID */
  jobId: string;
}

/**
 * 从 `agent:event` 载荷中提取载荷构建通知；非载荷事件返回 null。
 */
export function parsePayloadBuildEvent(payload: unknown): PayloadBuildEvent | null {
  if (typeof payload !== "object" || payload === null) return null;
  const record = payload as Record<string, unknown>;
  const head = record.Head;
  if (typeof head !== "object" || head === null) return null;
  if ((head as Record<string, unknown>).Event !== EVENT_CODE_GATE) return null;

  const body = record.Body;
  if (typeof body !== "object" || body === null) return null;
  const info = (body as Record<string, unknown>).Info;
  if (typeof info !== "object" || info === null) return null;

  const infoRecord = info as Record<string, unknown>;
  const status = typeof infoRecord.MessageType === "string" ? infoRecord.MessageType.trim() : "";
  const jobId = typeof infoRecord.Message === "string" ? infoRecord.Message.trim() : "";
  if (!status || !jobId) return null;
  return { status, jobId };
}

/** 判断该事件是否意味着载荷列表内容可能已变化。 */
export function shouldRefreshPayloadList(event: PayloadBuildEvent): boolean {
  return event.status === "done" || event.status === "imported" || event.status === "deleted";
}
