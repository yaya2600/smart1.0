// 统一列表里的远程目标行：9 列与会话表头严格对齐，单击行直接就地连接。
// 目标没有进程 / 睡眠 / 心跳这类 agent 字段，对应格留「—」，避免表格出现空洞。
import { Pencil, Play, Trash2 } from "lucide-react";
import { Button } from "../../../components/ui/button";
import { TableCell, TableRow } from "../../../components/ui/table";
import type { RemoteTarget } from "../../../lib/remoteApi";
import { formatLastUsedLabel, targetDisplayTitle } from "../../remote/TargetList";

/** 协议徽章与文案：只认契约里的 ssh / rdp 两种。 */
function protocolLabel(protocol: RemoteTarget["protocol"]): string {
  return protocol === "ssh" ? "SSH" : "RDP";
}

export interface RemoteTargetRowProps {
  /** 当前行对应的远程目标 */
  target: RemoteTarget;
  /** 正在发起连接的目标 id；命中时禁用连接按钮，避免连点建出重复会话 */
  connectingId: number | null;
  /** 单击行或连接按钮：就地打开终端 / 桌面 */
  onConnect: (target: RemoteTarget) => void;
  /** 打开编辑弹窗 */
  onEdit: (target: RemoteTarget) => void;
  /** 打开删除确认 */
  onDelete: (target: RemoteTarget) => void;
}

/** 渲染一条远程目标行（会话表格里的第二种行）。 */
export function RemoteTargetRow({
  target,
  connectingId,
  onConnect,
  onEdit,
  onDelete,
}: RemoteTargetRowProps) {
  const lastUsed = formatLastUsedLabel(target.lastUsedAtMs);
  const busy = connectingId === target.id;
  return (
    <TableRow
      className="session-row is-remote"
      tabIndex={0}
      aria-label={`${protocolLabel(target.protocol)} 目标 ${targetDisplayTitle(target)}，${target.host}:${target.port}`}
      onClick={() => onConnect(target)}
      onKeyDown={(event) => {
        // 与 Agent 行一致：Enter / Space 触发主操作（连接）
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onConnect(target);
        }
      }}
    >
      <TableCell className="col-id" data-label="会话">
        <div className="col-id-wrap">
          {/* 目标没有批量选择语义，勾选位留空，保持列宽与 Agent 行一致 */}
          <span className="col-id-check-placeholder" aria-hidden="true" />
          <div className="col-id-body">
            <div className="cell-primary session-id">
              <span className={`remote-proto-badge is-${target.protocol}`}>
                {protocolLabel(target.protocol)}
              </span>
            </div>
            <div className="cell-secondary">远程目标</div>
          </div>
        </div>
      </TableCell>
      <TableCell className="col-host" data-label="主机">
        <div className="cell-primary">{targetDisplayTitle(target)}</div>
        <div className="cell-secondary mono">
          {target.host}:{target.port}
        </div>
      </TableCell>
      <TableCell className="col-user" data-label="用户">
        <div className="cell-primary">{target.username || "—"}</div>
        <div className="cell-secondary">{protocolLabel(target.protocol)} 登录</div>
      </TableCell>
      <TableCell className="col-ip" data-label="IP 地址">
        <div className="cell-primary mono">{target.host}</div>
        <div className="cell-secondary mono">端口 {target.port}</div>
      </TableCell>
      <TableCell className="col-process" data-label="进程 / PID">
        <div className="cell-primary">—</div>
        <div className="cell-secondary">远程目标</div>
      </TableCell>
      <TableCell className="col-os" data-label="操作系统">
        <div className="cell-primary">{protocolLabel(target.protocol)}</div>
        <div className="cell-secondary">远程会话</div>
      </TableCell>
      <TableCell className="col-perm" data-label="权限">
        <div className="remote-cred">
          <span
            className={target.credentialRef === null ? "remote-cred-dot" : "remote-cred-dot is-ready"}
            aria-hidden="true"
          />
          <span>{target.credentialRef === null ? "未存凭据" : "已存凭据"}</span>
        </div>
      </TableCell>
      <TableCell className="col-sleep" data-label="睡眠 / 抖动">
        <div className="cell-primary">—</div>
        <div className="cell-secondary">—</div>
      </TableCell>
      <TableCell className="col-heartbeat" data-label="最后心跳">
        <div className="remote-row-tail">
          <div className="remote-row-last-used">
            <div className="cell-primary">{lastUsed === null ? "—" : "最近使用"}</div>
            <div className="cell-secondary mono">{lastUsed ?? "从未使用"}</div>
          </div>
          {/* 行内操作与单击行同一语义但各自独立：全部 stopPropagation，避免点编辑却先连上 */}
          <div className="remote-row-actions">
            <Button
              type="button"
              size="icon-sm"
              variant="ghost"
              aria-label={`连接 ${targetDisplayTitle(target)}`}
              title="连接"
              disabled={busy}
              onClick={(event) => {
                event.stopPropagation();
                onConnect(target);
              }}
            >
              <Play className="size-4" />
            </Button>
            <Button
              type="button"
              size="icon-sm"
              variant="ghost"
              aria-label={`编辑 ${targetDisplayTitle(target)}`}
              title="编辑"
              onClick={(event) => {
                event.stopPropagation();
                onEdit(target);
              }}
            >
              <Pencil className="size-4" />
            </Button>
            <Button
              type="button"
              size="icon-sm"
              variant="danger-soft"
              aria-label={`删除 ${targetDisplayTitle(target)}`}
              title="删除"
              onClick={(event) => {
                event.stopPropagation();
                onDelete(target);
              }}
            >
              <Trash2 className="size-4" />
            </Button>
          </div>
        </div>
      </TableCell>
    </TableRow>
  );
}