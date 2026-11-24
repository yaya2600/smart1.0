// 已打开会话的标签条：协议徽章 + 标题 + 状态 + 关闭按钮。
// 纯展示组件：数据由 SessionPane 轮询提供，这里只负责选中与关闭回调。
import { X } from "lucide-react";
import { Button } from "../../components/ui/button";
import type { RemoteSessionInfo, RemoteSessionState } from "../../lib/remoteApi";

/** 状态中文文案；与后端 SessionState 的四个取值一一对应。 */
const STATE_TEXT: Record<RemoteSessionState, string> = {
  connecting: "连接中",
  ready: "就绪",
  closed: "已关闭",
  failed: "失败",
};

/** 会话显示名：优先用目标标题，没有标题时退回 host:port。 */
export function sessionDisplayTitle(session: RemoteSessionInfo): string {
  return session.title.trim() !== "" ? session.title : `${session.host}:${session.port}`;
}

/**
 * 会话标签条。
 * @param sessions 当前全部会话快照
 * @param selectedId 当前选中的会话 id
 * @param onSelect 点击标签切换会话
 * @param onClose 点击右上角关闭按钮
 */
export function SessionTabs({
  sessions,
  selectedId,
  onSelect,
  onClose,
}: {
  sessions: RemoteSessionInfo[];
  selectedId: number | null;
  onSelect: (sessionId: number) => void;
  onClose: (sessionId: number) => void;
}) {
  return (
    <div className="remote-session-tabs" role="tablist" aria-label="已打开会话">
      {sessions.map((session) => {
        const selected = session.sessionId === selectedId;
        const name = sessionDisplayTitle(session);
        return (
          <div
            key={session.sessionId}
            className={selected ? "remote-session-tab is-selected" : "remote-session-tab"}
            role="presentation"
          >
            <Button
              type="button"
              variant="ghost"
              role="tab"
              aria-selected={selected}
              className="remote-session-main"
              onClick={() => onSelect(session.sessionId)}
            >
              <span className={`remote-proto-badge is-${session.protocol}`}>
                {session.protocol === "ssh" ? "SSH" : "RDP"}
              </span>
              <span className="remote-session-name">{name}</span>
              <span className={`remote-session-state is-${session.state}`}>{STATE_TEXT[session.state]}</span>
            </Button>
            <Button
              type="button"
              size="icon-sm"
              variant="ghost"
              className="remote-session-close"
              title="关闭会话"
              aria-label={`关闭 ${name}`}
              onClick={() => onClose(session.sessionId)}
            >
              <X className="size-3.5" />
            </Button>
          </div>
        );
      })}
    </div>
  );
}