// 会话总览页的通用子组件：筛选下拉菜单（FilterMenu）+ 单行会话（SessionRow）。
// 从 Overview.tsx 拆出，避免单文件超过 300 行（AGENTS.md 大型任务策略）。
//
// 命名对应原型 pic/index.html：
//   FilterMenu ↔ .menu-wrap / .filter-btn / .menu（原型 body 120-160 行）
//   SessionRow ↔ tbody 里的 .session-row 行（原型 body 168-300 行）
import { useEffect, useRef, useState } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import { heartbeatGrade, permPillClass } from "../lib/sessionFilter";
import { IconCheck, IconChevronDown } from "./icons";
import { TableRow, TableCell } from "./ui/table";
import { Checkbox } from "./ui/checkbox";

/**
 * 筛选下拉菜单：点击组件外部即收起的通用下拉。
 * @param title 菜单上方小标题（原型 menu-label）
 * @param options 可选项值列表
 * @param labels 值 → 界面文案映射
 * @param value 当前选中值
 * @param onChange 选中回调
 */
export function FilterMenu({
  title,
  options,
  labels,
  value,
  onChange,
}: {
  title: string;
  options: string[];
  labels: Record<string, string>;
  value: string;
  onChange: (next: string) => void;
}) {
  // 菜单展开态
  const [open, setOpen] = useState(false);
  // 外层容器引用：判断点击是否落在组件内
  const wrap = useRef<HTMLDivElement>(null);

  // 展开时监听 document 点击，点在组件外则收起
  useEffect(() => {
    if (!open) return;
    const onDocClick = (event: MouseEvent) => {
      if (!wrap.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("click", onDocClick);
    return () => document.removeEventListener("click", onDocClick);
  }, [open]);

  return (
    <div className={open ? "menu-wrap is-open" : "menu-wrap"} ref={wrap}>
      <button
        className={value === "all" ? "filter-btn" : "filter-btn is-active"}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className="filter-key">{title}</span>
        <span className="filter-value">{labels[value]}</span>
        <IconChevronDown className="i-12 chev" />
      </button>
      <div className="menu" role="menu" aria-label={`按${title}筛选`}>
        <div className="menu-label">{title}</div>
        {options.map((opt) => {
          const checked = opt === value;
          return (
            <button
              key={opt}
              className={checked ? "menu-item is-checked" : "menu-item"}
              role="menuitemradio"
              aria-checked={checked}
              onClick={() => {
                onChange(opt);
                setOpen(false);
              }}
            >
              <IconCheck className="i-14 check" />
              {labels[opt]}
            </button>
          );
        })}
      </div>
    </div>
  );
}

/**
 * 单条会话行：9 列单元格 + data-* 属性（供 CSS 按 agent/os/status 着色）。
 * @param row 会话记录
 * @param selected 是否当前选中（高亮行）
 * @param onOpen 点击/回车回调，打开详情抽屉
 */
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
export function SessionRow({
  row,
  selected,
  checked,
  onOpen,
  onSelect,
}: {
  row: SessionRecord;
  /** 是否为详情抽屉当前打开的会话（行高亮） */
  selected: boolean;
  /** 是否被批量勾选 */
  checked: boolean;
  /** 普通单击 / 回车：打开详情 */
  onOpen: (row: SessionRecord) => void;
  /** Ctrl / Shift 单击或勾选复选框：改变批量选区 */
  onSelect: (key: string, ctrl: boolean, shift: boolean) => void;
}) {
  // selected=抽屉当前行，checked=批量选中行；两种高亮可以叠加
  const classes = ["session-row"];
  if (selected) classes.push("is-selected");
  if (checked) classes.push("is-picked");

  return (
    <TableRow
      className={classes.join(" ")}
      tabIndex={0}
      aria-label={`会话 ${row.id}，主机 ${row.host}，${row.status === "active" ? "活跃" : "休眠"}`}
      aria-selected={checked}
      data-agent={row.agent}
      data-os={row.os}
      data-status={row.status}
      onClick={(event) => {
        const ctrl = event.ctrlKey || event.metaKey;
        // Ctrl / Shift 单击用于批量选择，不打开详情；普通单击保持原型行为
        if (ctrl || event.shiftKey) {
          event.preventDefault();
          onSelect(row.id, ctrl, event.shiftKey);
          return;
        }
        onOpen(row);
      }}
      onKeyDown={(event) => {
        // 原型行支持 Enter / Space 打开详情
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onOpen(row);
        }
      }}
    >
      <TableCell className="col-id" data-label="会话">
        <div className="col-id-wrap">
          <Checkbox
            checked={checked}
            aria-label={`选择会话 ${row.id}`}
            // 勾选语义在 click 上处理：Shift 是区间连选，只能从鼠标事件里读修饰键，
            // onCheckedChange 拿不到原始事件；受控值仍由父级 checked 决定。
            onClick={(event) => {
              event.stopPropagation();
              onSelect(row.id, true, event.shiftKey);
            }}
            // 行本身把 Space 当作「打开详情」，这里拦掉键盘冒泡，避免勾选时同时开抽屉。
            onKeyDown={(event) => event.stopPropagation()}
          />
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
      <TableCell className="col-process" data-label="进程 / PID">
        <div className="cell-primary">{row.process}</div>
        <div className="cell-secondary">PID {row.pid}</div>
      </TableCell>
      <TableCell className="col-os" data-label="操作系统">
        <div className="cell-primary">{row.os}</div>
        <div className="cell-secondary">{row.arch}</div>
      </TableCell>
      <TableCell className="col-perm" data-label="权限">
        <span className={permPillClass(row.perm)}>{row.perm}</span>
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
