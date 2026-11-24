// 远程目标卡片列表：只负责显示与选择 / 编辑 / 删除回调，不读后端、不发请求。
// 卡片主按钮承担「选中」语义，编辑与删除按钮放在同一行的独立操作区，避免按钮嵌套。

import { Pencil, Trash2 } from "lucide-react";
import { Button } from "../../components/ui/button";
import type { RemoteTarget } from "../../lib/remoteApi";

/** 卡片主标题：用户填了备注就用备注，否则退回「用户@主机」。 */
export function targetDisplayTitle(target: RemoteTarget): string {
  const title = target.title.trim();
  if (title !== "") return title;
  return target.username !== "" ? `${target.username}@${target.host}` : target.host;
}

/** 两位补零：日期展示固定宽度，避免列表里冒号上下跳动。 */
function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/** 把最近使用时间格式化成「mm-dd hh:mm」；null 表示从未使用。 */
export function formatLastUsedLabel(ms: number | null): string | null {
  if (ms === null) return null;
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return null;
  return `${pad2(date.getMonth() + 1)}-${pad2(date.getDate())} ${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
}

/** 协议徽章文案：只认契约里的两种协议。 */
function protocolLabel(protocol: RemoteTarget["protocol"]): string {
  return protocol === "ssh" ? "SSH" : "RDP";
}

export interface TargetListProps {
  /** 已按当前页签过滤好的目标。 */
  targets: RemoteTarget[];
  /** 当前选中的目标 ID；null 表示没有选中。 */
  selectedId: number | null;
  /** 点击卡片切换选中。 */
  onSelect: (id: number) => void;
  /** 打开编辑表单。 */
  onEdit: (target: RemoteTarget) => void;
  /** 请求删除（由页面弹二次确认）。 */
  onDelete: (target: RemoteTarget) => void;
}

/** 目标卡片列表。 */
export function TargetList({ targets, selectedId, onSelect, onEdit, onDelete }: TargetListProps) {
  return (
    <ul className="remote-target-list" aria-label="远程目标列表">
      {targets.map((target) => {
        const selected = target.id === selectedId;
        const lastUsed = formatLastUsedLabel(target.lastUsedAtMs);
        const hasCredential = target.credentialRef !== null;
        return (
          <li key={target.id}>
            <article className={selected ? "remote-target is-selected" : "remote-target"}>
              <Button
                type="button"
                variant="ghost"
                className="remote-target-main"
                aria-pressed={selected}
                onClick={() => onSelect(target.id)}
              >
                <span className="remote-target-head">
                  <span className="remote-target-title">{targetDisplayTitle(target)}</span>
                  <span className={`remote-proto-badge is-${target.protocol}`}>
                    {protocolLabel(target.protocol)}
                  </span>
                </span>
                <span className="remote-target-address mono">
                  {target.host}:{target.port}
                </span>
                <span className="remote-target-meta">
                  <span className="remote-cred">
                    <span
                      className={hasCredential ? "remote-cred-dot is-ready" : "remote-cred-dot"}
                      aria-hidden="true"
                    />
                    {hasCredential ? "已存凭据" : "未存凭据"}
                  </span>
                  {lastUsed !== null ? (
                    <span className="remote-target-last">最近使用 {lastUsed}</span>
                  ) : null}
                </span>
              </Button>
              <div className="remote-target-actions">
                <Button
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  title="编辑目标"
                  aria-label={`编辑 ${targetDisplayTitle(target)}`}
                  onClick={() => onEdit(target)}
                >
                  <Pencil className="i-14" />
                </Button>
                <Button
                  type="button"
                  size="icon-sm"
                  variant="danger-soft"
                  title="删除目标"
                  aria-label={`删除 ${targetDisplayTitle(target)}`}
                  onClick={() => onDelete(target)}
                >
                  <Trash2 className="i-14" />
                </Button>
              </div>
            </article>
          </li>
        );
      })}
    </ul>
  );
}