// 会话总览页的通用子组件：单行会话（SessionRow）。
// 会话筛选已收敛为「页签 + 搜索 + 仅在线」，监听器 / 权限两个下拉（FilterMenu）连同样式一并下线。
// 命名对应原型 pic/index.html：SessionRow ↔ tbody 里的 .session-row 行（原型 body 168-300 行）。
import type { MouseEvent as ReactMouseEvent } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import { heartbeatGrade, permPillClass } from "../lib/sessionFilter";
import { TableRow, TableCell } from "./ui/table";

/** Windows 未加域机器的默认工作组名：全大写但不是域名，不能判成域账户。 */
const WORKGROUP_NAME = "WORKGROUP";

/**
 * 账户类型文案。
 * 判定顺序：
 * 1. 空值 / 占位 "--" → 本地账户；
 * 2. 等于 WORKGROUP（大小写不敏感）→ 本地账户（工作组不是域）；
 * 3. 含点号（形如 corp.lab）或全大写 NetBIOS 域名（形如 CORP）→ 域账户；
 * 4. 其余（大小写混合的机器名/工作组名）→ 本地账户。
 */
function accountKind(domain: string): string {
  const trimmed = domain?.trim() ?? "";
  if (trimmed === "" || trimmed === "--") return "本地账户";
  if (trimmed.toUpperCase() === WORKGROUP_NAME) return "本地账户";
  if (trimmed.includes(".")) return "域账户";
  return trimmed === trimmed.toUpperCase() ? "域账户" : "本地账户";
}

/**
 * 单条会话行：8 列单元格 + data-* 属性（供 CSS 按 agent/os/status 着色）。
 * 选择规则与 Windows 资源管理器一致：普通单击只选本行，Ctrl 切换，Shift 连选；
 * 双击或 Enter 才打开会话，避免多选时每次点击都触发一次连接动作。
 * @param row 会话记录
 * @param selected 是否当前打开抽屉的会话（行高亮）
 * @param picked 是否被批量选中
 * @param onOpen 双击 / 回车回调，打开会话
 * @param onPick 单击回调，改变批量选区
 * @param onContextMenu 右键回调：把「行 + 原始事件」交给父级，由父级负责 preventDefault 与弹菜单
 */
export function SessionRow({
  row,
  selected,
  picked,
  onOpen,
  onPick,
  onContextMenu,
}: {
  row: SessionRecord;
  /** 是否为详情抽屉当前打开的会话（行高亮） */
  selected: boolean;
  /** 是否被批量选中（浅蓝底 + 左侧细条） */
  picked: boolean;
  /** 双击 / 回车：打开会话 */
  onOpen: (row: SessionRecord) => void;
  /** 单击：改变批量选区（ctrl / shift 由调用方从原始事件读出） */
  onPick: (key: string, ctrl: boolean, shift: boolean) => void;
  /** 右键：把行与事件交给父级；不传则不接管浏览器默认菜单 */
  onContextMenu?: (row: SessionRecord, event: ReactMouseEvent) => void;
}) {
  // selected=抽屉当前行，picked=批量选中行；两种高亮可以叠加
  const classes = ["session-row"];
  if (selected) classes.push("is-selected");
  if (picked) classes.push("is-picked");

  return (
    <TableRow
      className={classes.join(" ")}
      tabIndex={0}
      aria-label={`会话 ${row.id}，主机 ${row.host}，${row.status === "active" ? "活跃" : "休眠"}`}
      aria-selected={picked}
      data-agent={row.agent}
      data-os={row.os}
      data-status={row.status}
      onClick={(event) => {
        // 单击同时挪选区和高亮：表下活动窗口立刻展示这台主机的详情。
        // Ctrl / Shift 仍走原多选语义，批量区间不受影响。
        onPick(row.id, event.ctrlKey || event.metaKey, event.shiftKey);
        onOpen(row);
      }}
      // 右键只上抛事件：preventDefault 与菜单定位归父级，行组件保持无状态
      onContextMenu={onContextMenu ? (event) => onContextMenu(row, event) : undefined}
      onKeyDown={(event) => {
        // 键盘保持原型语义：Enter / Space 打开会话
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onOpen(row);
        }
      }}
    >
      <TableCell className="col-id" data-label="会话">
        <div className="col-id-body">
          <div className="cell-primary session-id">
            <span
              className={row.status === "active" ? "status-dot" : "status-dot is-sleep"}
              aria-hidden="true"
            />
            <span className="mono">{row.id}</span>
          </div>
          <div className="cell-secondary">{row.agent} agent</div>
        </div>
      </TableCell>
      <TableCell className="col-host" data-label="主机">
        <div className="cell-primary">{row.host}</div>
        <div className="cell-secondary mono">{row.domain}</div>
      </TableCell>
      <TableCell className="col-user" data-label="用户">
        <div className="cell-primary">{row.user}</div>
        <div className="cell-secondary">{accountKind(row.domain)}</div>
      </TableCell>
      <TableCell className="col-ip" data-label="IP 地址">
        <div className="cell-primary mono">{row.ip}</div>
        <div className="cell-secondary mono">{row.listener}</div>
      </TableCell>
      <TableCell className="col-procperm" data-label="进程 · 权限">
        <div className="cell-primary">{row.process}</div>
        <div className="cell-secondary procperm-line">
          <span className="mono">PID {row.pid}</span>
          <span className="procperm-sep" aria-hidden="true">
            ·
          </span>
          <span className={permPillClass(row.perm)}>{row.perm}</span>
        </div>
      </TableCell>
      <TableCell className="col-os" data-label="操作系统">
        <div className="cell-primary">{row.os}</div>
        <div className="cell-secondary">{row.arch}</div>
      </TableCell>
      <TableCell className="col-sleep" data-label="睡眠 / 抖动">
        <div className="cell-primary mono">{row.sleep}s</div>
        <div className="cell-secondary">抖动 {row.jitter}%</div>
      </TableCell>
      <TableCell className="col-heartbeat" data-label="最后心跳">
        <div className={`cell-primary heartbeat-ago is-${heartbeatGrade(row.heartbeat)}`}>
          {row.heartbeatLabel}
        </div>
        <div className="cell-secondary mono">{row.exact}</div>
      </TableCell>
    </TableRow>
  );
}