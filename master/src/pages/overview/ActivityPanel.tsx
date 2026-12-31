// 浮动活动窗口：右键菜单选「主机详情」后，贴在页脚上方展示该行主机信息。
// 只渲染父级指定的一行（Agent 会话或远程目标），不读全局状态、不发请求；
// 字段全部取自 sessionTypes.ts 与 remoteApi.ts 的既有契约，不新增也不臆造字段。
import { useRef, type PointerEvent as ReactPointerEvent } from "react";
import { Copy } from "lucide-react";
import { Button } from "../../components/ui/button";
import { useToast } from "../../components/ui/toast";
import { IconClose } from "../../components/icons";
import { writeClipboardText } from "../../lib/clipboard";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget } from "../../lib/remoteApi";
import { formatLatency, formatPersistenceList } from "../../lib/sessionInstallFormat";

/** 活动窗口最小高度（像素）：再矮就放不下一行字段，拖到此处即停。 */
const MIN_HEIGHT = 160;
/** 活动窗口最大高度（像素）：上限防止把上方会话表格挤到不可用。 */
const MAX_HEIGHT = 420;
/** 拖高条厚度（像素）：够指针命中，又不至于占据可见的版面。 */
const RESIZE_HANDLE_HEIGHT = 6;
/** 字段为空时的占位符：与表格里的「—」保持一致。 */
const EMPTY_VALUE = "—";
/** 鼠标左键的 event.button 取值；其余按键不进入拖高流程。 */
const PRIMARY_POINTER_BUTTON = 0;

/** 活动窗口展示的数据；null 表示没有命中任何行，显示占位文案。 */
export type ActivityView =
  { kind: "agent"; row: SessionRecord } | { kind: "remote"; target: RemoteTarget; connected: boolean } | null;

export interface ActivityAction {
  id: string;
  label: string;
  /** danger 用红色描边按钮 */
  tone?: "default" | "danger";
  disabled?: boolean;
  reason?: string;
}

export interface ActivityPanelProps {
  view: ActivityView;
  /** 右下角动作按钮，由页面按行类型决定 */
  actions: ActivityAction[];
  onAction: (id: string) => void;
  /** 关闭浮动窗口：父级把可见性置 false，组件整体卸载 */
  onClose: () => void;
  /** 面板高度（像素），由父级持久化 */
  height: number;
  onHeightChange: (height: number) => void;
}

/** 一个「标签 / 值」字段；统一结构便于 Agent 与远程目标共用网格渲染。 */
interface ActivityField {
  /** 字段中文标签，同时充当 React key（同一视图内标签唯一）。 */
  label: string;
  /** 已格式化好的展示值，长路径交给 CSS 省略，不在组件里截断。 */
  value: string;
  /** 可选的一键复制原文（如安装路径） */
  copyText?: string;
}

/** 把拖拽算出的高度限制在允许区间内。 */
function clampHeight(height: number): number {
  return Math.min(MAX_HEIGHT, Math.max(MIN_HEIGHT, height));
}

/** Agent 会话字段：顺序即网格里的阅读顺序。 */
function agentFields(row: SessionRecord): ActivityField[] {
  // 域存在时才拼 domain\user，避免空域出现前导反斜杠。
  const loginName = row.domain ? `${row.domain}\\${row.user}` : row.user;
  const installPath = row.processPath?.trim() || "";
  const latency = formatLatency(row.rttMs, {
    source: row.rttSource ?? undefined,
    offline: row.status !== "active",
  });
  return [
    { label: "IP 地址", value: row.ip },
    { label: "登录用户", value: loginName },
    { label: "操作系统", value: `${row.os} · ${row.arch}` },
    { label: "权限", value: row.perm },
    { label: "进程", value: `${row.process} (${row.pid})` },
    {
      label: "安装路径",
      value: installPath || "内存运行（无磁盘路径）",
      ...(installPath ? { copyText: installPath } : {}),
    },
    { label: "持久化", value: formatPersistenceList(row.persistence) },
    {
      label: "网络延迟",
      value: latency.text === "—" ? "未测量" : `${latency.text}${row.rttSource ? ` (${row.rttSource.toUpperCase()})` : ""}`,
    },
    { label: "心跳", value: `${row.heartbeatLabel} · ${row.exact}` },
    { label: "首次上线", value: row.firstSeen },
    { label: "监听器", value: row.listener },
  ];
}

/** 远程目标字段：协议、凭据与最近使用都按远端契约取值。 */
function remoteFields(target: RemoteTarget, connected: boolean): ActivityField[] {
  // 协议只认契约里的 ssh / rdp 两种，其余取值在类型层已被排除。
  const protocol = target.protocol === "ssh" ? "SSH" : "RDP";
  return [
    { label: "主机", value: `${target.host}:${target.port}` },
    { label: "登录用户", value: target.username || EMPTY_VALUE },
    { label: "协议", value: protocol },
    { label: "标题", value: target.title || EMPTY_VALUE },
    { label: "凭据", value: target.credentialRef === null ? "未存凭据" : "已存凭据" },
    { label: "状态", value: connected ? "已连接（会话已开）" : "未连接" },
    {
      label: "最近使用",
      value: target.lastUsedAtMs === null ? "从未使用" : new Date(target.lastUsedAtMs).toLocaleString(),
    },
  ];
}

/** 拖拽期间要记住的起点：起始指针纵坐标与起始面板高度。 */
interface DragOrigin {
  /** pointerdown 时的 clientY（像素，相对视口）。 */
  startY: number;
  /** pointerdown 时的面板高度（像素）。 */
  startHeight: number;
}

/** 渲染浮动活动窗口：拖高条、标题条、字段网格与动作区。 */
export function ActivityPanel({
  view,
  actions,
  onAction,
  onClose,
  height,
  onHeightChange,
}: ActivityPanelProps) {
  // 拖拽状态放 ref：pointermove 频率高，不需要触发重渲染。
  const dragRef = useRef<DragOrigin | null>(null);
  const toast = useToast();

  /** 复制字段原文并给出成功/失败提示，避免剪贴板被拒时静默失败。 */
  const handleCopyField = (text: string) => {
    void writeClipboardText(text).then((ok) => {
      toast(ok ? "已复制" : "复制失败：剪贴板不可用或权限被拒绝", ok ? "info" : "error");
    });
  };

  const handlePointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    // 只响应左键；右键留给页面菜单。
    if (event.button !== PRIMARY_POINTER_BUTTON) {
      return;
    }
    event.preventDefault();
    // 捕获指针：即使光标移出细条，pointermove / pointerup 仍回到这里。
    event.currentTarget.setPointerCapture(event.pointerId);
    dragRef.current = { startY: event.clientY, startHeight: height };
  };

  const handlePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (drag === null) {
      return;
    }
    // 向上拖动（clientY 变小）时面板变高，因此用起始 Y 减当前 Y。
    const nextHeight = drag.startHeight + (drag.startY - event.clientY);
    onHeightChange(clampHeight(nextHeight));
  };

  const handlePointerEnd = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (dragRef.current === null) {
      return;
    }
    dragRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  };

  // 标题条右侧的对象名；未命中时给出明确占位。
  const subject = view === null ? "未选择主机" : view.kind === "agent" ? view.row.host : view.target.host;

  const fields: ActivityField[] =
    view === null
      ? []
      : view.kind === "agent"
        ? agentFields(view.row)
        : remoteFields(view.target, view.connected);

  return (
    <section
      className="flex flex-col overflow-hidden bg-surface pointer-events-auto max-h-[min(420px,calc(100%-48px))] max-[1100px]:max-h-[280px] border border-line rounded-[10px] shadow-[0_10px_30px_var(--focus-ring)]"
      style={{ height }}
    >
      {/* 拖高条贴面板最上沿：向上拖变高，与浮动窗口从底部生长的方向一致。 */}
      <div
        className="flex-none bg-transparent hover:bg-accent-line active:bg-accent-line"
        role="separator"
        aria-orientation="horizontal"
        aria-label="拖动调整活动窗口高度"
        style={{
          height: RESIZE_HANDLE_HEIGHT,
          cursor: "ns-resize",
          touchAction: "none",
        }}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerEnd}
        onPointerCancel={handlePointerEnd}
        onLostPointerCapture={handlePointerEnd}
      />

      <div className="flex items-center flex-[0_0_32px] gap-2 h-8 pl-3 pr-2 max-[820px]:pl-2">
        <span className="text-text-2 text-xs font-semibold tracking-[0.02em] whitespace-nowrap">主机详情</span>
        <span
          className="flex-1 min-w-0 overflow-hidden text-text font-mono text-xs text-ellipsis whitespace-nowrap"
          title={subject}
        >
          {subject}
        </span>
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          className="ml-auto"
          aria-label="关闭活动窗口"
          title="关闭活动窗口"
          onClick={onClose}
        >
          <IconClose className="size-4" />
        </Button>
      </div>

      {view === null ? (
        <div className="grid flex-1 place-items-center p-3 text-text-3 text-[12.5px]">
          右键任意行 → 主机详情查看主机信息
        </div>
      ) : (
        <dl className="grid flex-1 grid-cols-[repeat(auto-fill,minmax(190px,1fr))] max-[1100px]:grid-cols-[repeat(auto-fill,minmax(160px,1fr))] gap-x-[18px] gap-y-1.5 content-start min-h-0 m-0 px-3 py-2.5 overflow-auto">
          {fields.map((field) => (
            <div
              className="min-w-0 [&_dt]:text-text-3 [&_dt]:text-xs [&_dt]:leading-[1.4] [&_dd]:m-0 [&_dd]:overflow-hidden [&_dd]:text-text [&_dd]:text-[12.5px] [&_dd]:text-ellipsis [&_dd]:whitespace-nowrap"
              key={field.label}
            >
              <dt>{field.label}</dt>
              {/* 值不截断：长路径由 dd 的省略样式处理；可复制字段附带微按钮。 */}
              <dd className="flex items-center gap-1" title={field.value}>
                <span className="min-w-0 truncate">{field.value}</span>
                {field.copyText ? (
                  <button
                    type="button"
                    className="inline-flex size-5 shrink-0 items-center justify-center rounded text-text-3 hover:bg-surface-2 hover:text-text"
                    title="复制安装路径"
                    aria-label="复制安装路径"
                    onClick={() => handleCopyField(field.copyText ?? "")}
                  >
                    <Copy className="size-3" />
                  </button>
                ) : null}
              </dd>
            </div>
          ))}
        </dl>
      )}

      <div className="flex flex-[0_0_auto] justify-end gap-2 px-3 py-2 border-t border-line">
        {actions.map((action) => (
          <Button
            key={action.id}
            type="button"
            size="sm"
            // 本仓库 Button 没有 destructive / outline，用语义等价的 danger-soft / soft：
            // danger-soft 为红字红描边，soft 为白底描边，观感与原契约一致。
            variant={action.tone === "danger" ? "danger-soft" : "soft"}
            disabled={action.disabled}
            title={action.reason}
            onClick={() => onAction(action.id)}
          >
            {action.label}
          </Button>
        ))}
      </div>
    </section>
  );
}
