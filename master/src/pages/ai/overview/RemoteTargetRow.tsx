// 统一列表里的远程目标行：8 列与会话表头严格对齐，交互与会话行完全一致。
// 单击只改选区（Ctrl 切换 / Shift 连选），双击或回车才连接，避免多选时误连。
// 目标没有进程 / 权限 / 睡眠这类 agent 字段，对应格留「—」；权限列改显示凭据状态。
import type { MouseEvent as ReactMouseEvent } from "react";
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
  /** 是否被批量选中（与会话行共用同一种浅蓝底高亮） */
  picked: boolean;
  /** 正在发起连接的目标 id；命中时行标记 aria-busy，防连点建出重复会话 */
  connectingId: number | null;
  /** 双击 / 回车：就地打开终端 / 桌面 */
  onConnect: (target: RemoteTarget) => void;
  /** 单击：改变批量选区（ctrl / shift 由调用方从原始事件读出） */
  onPick: (key: string, ctrl: boolean, shift: boolean) => void;
  /** 右键：把目标与事件交给父级；不传则不接管浏览器默认菜单 */
  onContextMenu?: (target: RemoteTarget, event: ReactMouseEvent) => void;
}

/** 渲染一条远程目标行（会话表格里的第二种行）。 */
export function RemoteTargetRow({
  target,
  picked,
  connectingId,
  onConnect,
  onPick,
  onContextMenu,
}: RemoteTargetRowProps) {
  const lastUsed = formatLastUsedLabel(target.lastUsedAtMs);
  const busy = connectingId === target.id;
  // 远程行与 Agent 行共用一套选区，键加 remote- 前缀避免与数字会话 id 撞车。
  const pickKey = `remote-${target.id}`;
  // 与会话行同一套选中样式，避免多选时远程行没有视觉反馈。
  const classes = picked ? "session-row is-remote is-picked" : "session-row is-remote";
  return (
    <TableRow
      className={classes}
      tabIndex={0}
      aria-selected={picked}
      aria-label={`${protocolLabel(target.protocol)} 目标 ${targetDisplayTitle(target)}，${target.host}:${target.port}`}
      aria-busy={busy}
      onClick={(event) => {
        onPick(pickKey, event.ctrlKey || event.metaKey, event.shiftKey);
      }}
      // 与会话行同一契约：右键只上抛，菜单由父级统一渲染
      onContextMenu={onContextMenu ? (event) => onContextMenu(target, event) : undefined}
      onDoubleClick={() => onConnect(target)}
      onKeyDown={(event) => {
        // 与 Agent 行一致：Enter / Space 触发主操作（连接）
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onConnect(target);
        }
      }}
    >
      <TableCell className="col-id" data-label="会话">
        <div className="col-id-body">
          <div className="cell-primary session-id">
            <span className={`remote-proto-badge is-${target.protocol}`}>
              {protocolLabel(target.protocol)}
            </span>
          </div>
          <div className="cell-secondary">远程目标</div>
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
      <TableCell className="col-procperm" data-label="进程 · 权限">
        <div className="cell-primary">—</div>
        <div className="cell-secondary">
          <span className="remote-cred">
            <span
              className={target.credentialRef === null ? "remote-cred-dot" : "remote-cred-dot is-ready"}
              aria-hidden="true"
            />
            <span>{target.credentialRef === null ? "未存凭据" : "已存凭据"}</span>
          </span>
        </div>
      </TableCell>
      <TableCell className="col-os" data-label="操作系统">
        <div className="cell-primary">{protocolLabel(target.protocol)}</div>
        <div className="cell-secondary">远程会话</div>
      </TableCell>
      <TableCell className="col-sleep" data-label="睡眠 / 抖动">
        <div className="cell-primary">—</div>
        <div className="cell-secondary">—</div>
      </TableCell>
      <TableCell className="col-heartbeat" data-label="最后心跳">
        <div className="cell-primary">{lastUsed === null ? "—" : "最近使用"}</div>
        <div className="cell-secondary mono">{lastUsed ?? "从未使用"}</div>
      </TableCell>
    </TableRow>
  );
}