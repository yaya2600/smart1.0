// 监听器表格区：表头 + 数据行 + 空态。
// 只做渲染，不持有写操作状态；启停、编辑、删除、证书热加载与重试都通过 props 回传给页面层。
// 空态与表格互斥显示，复用首页 .table-wrap.is-empty 的卡片样式。
import { IconInbox, IconRadar, IconWarning } from "../../components/icons";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { ListenerRow } from "../../components/ListenerRow";
import type { ListenerActionKind } from "../../lib/listenerActions";
import type { ApiListenerSummary } from "../../lib/listenerTypes";
import { Table, TableHeader, TableBody, TableRow, TableHead } from "../../components/ui/table";

/** 状态筛选：all=全部、running=运行中、inactive=未运行（含 Created/Stopped/Error）。 */
export type StatusFilter = "all" | "running" | "inactive";

/** 表头列定义：6 列真单行，顺序必须与 ListenerRow 的 <td> 顺序严格一致。 */
const HEADER_COLUMNS: { className: string; label: string; align?: "right" }[] = [
  { className: "col-name", label: "名称" },
  { className: "col-proto", label: "协议 / TLS" },
  { className: "col-bind", label: "监听地址" },
  { className: "col-target", label: "回连目标" },
  { className: "col-status", label: "状态" },
  { className: "col-actions", label: "操作", align: "right" },
];

/** 表格区入参。 */
export interface ListenerTableProps {
  /** 当前页要渲染的监听器 */
  listeners: ApiListenerSummary[];
  /** 当前筛选后可见总数（空态判定与统计用） */
  totalVisible: number;
  /** 首屏是否仍在加载 */
  loading: boolean;
  /** 是否从未成功加载过且当前失败 */
  errorOnly: boolean;
  /** 刷新错误文本；无错误为 null */
  error: string | null;
  /** 当前筛选条件，决定空态文案 */
  filter: StatusFilter;
  /** 刷新请求进行中，禁用重试按钮 */
  refreshing: boolean;
  /** 按监听器名记录的行内操作状态 */
  pendingActions: Record<string, ListenerActionKind | undefined>;
  /** 启动监听器 */
  onStart: (name: string) => void;
  /** 停止监听器 */
  onStop: (name: string) => void;
  /** 打开编辑弹窗 */
  onEdit: (listener: ApiListenerSummary) => void;
  /** 打开删除确认弹窗 */
  onDelete: (listener: ApiListenerSummary) => void;
  /** 打开证书热加载弹窗 */
  onReloadTls: (listener: ApiListenerSummary) => void;
  /** 复制证书 SHA-256 指纹 */
  onCopyFingerprint?: (listener: ApiListenerSummary, fingerprint: string) => void;
  /** 一键导出证书 PEM 文件 */
  onExportCert?: (listener: ApiListenerSummary) => void;
  /** 首次加载失败后的重试 */
  onRetry: () => void;
  /** 空态直接打开新建监听器弹窗 */
  onCreate: () => void;
  /** 筛选无结果时回到「全部」 */
  onClearFilter: () => void;
}

export function ListenerTable({
  listeners,
  totalVisible,
  loading,
  errorOnly,
  error,
  filter,
  refreshing,
  pendingActions,
  onStart,
  onStop,
  onEdit,
  onDelete,
  onReloadTls,
  onCopyFingerprint,
  onExportCert,
  onRetry,
  onCreate,
  onClearFilter,
}: ListenerTableProps) {
  // 空态判定：筛选后没有数据，或首屏仍在加载
  const isEmpty = totalVisible === 0;

  /** 空态正文：加载中 / 加载失败 / 筛选无结果 / 确实没有监听器。 */
  const emptyText = errorOnly
    ? error
    : loading
      ? "正在从 Core 读取真实配置。"
      : filter === "all"
        ? "当前没有已配置的监听器。"
        : "切换筛选条件查看其他监听器。";

  return (
    <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
      <Table className="session-table listener-table">
        <TableHeader>
          <TableRow>
            {HEADER_COLUMNS.map((column) => (
              <TableHead
                key={column.className}
                className={column.align === "right" ? `${column.className} text-right` : column.className}
              >
                {column.label}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {listeners.map((listener) => (
            <ListenerRow
              key={listener.name}
              listener={listener}
              pending={pendingActions[listener.name]}
              onStart={onStart}
              onStop={onStop}
              onEdit={onEdit}
              onDelete={onDelete}
              onReloadTls={onReloadTls}
              onCopyFingerprint={onCopyFingerprint}
              onExportCert={onExportCert}
            />
          ))}
        </TableBody>
      </Table>

      {/* 空态：加载中 / 加载失败 / 无监听器 / 筛选无结果 */}
      <EmptyState
        table
        isError={errorOnly}
        icon={
          errorOnly ? (
            <IconWarning className="i-20" />
          ) : loading ? (
            <IconRadar className="i-20" />
          ) : (
            <IconInbox className="i-20" />
          )
        }
        title={
          errorOnly
            ? "无法加载监听器"
            : loading
              ? "正在加载监听器…"
              : filter === "all"
                ? "还没有监听器"
                : "没有匹配的监听器"
        }
        description={emptyText}
        actions={
          <>
            {errorOnly ? (
              <Button variant="soft" type="button" onClick={onRetry} disabled={refreshing}>
                重试
              </Button>
            ) : null}
            {!errorOnly && !loading && filter === "all" ? (
              <Button variant="primary" type="button" onClick={onCreate}>
                新建监听器
              </Button>
            ) : null}
            {!errorOnly && !loading && filter !== "all" ? (
              <Button variant="soft" type="button" onClick={onClearFilter}>
                查看全部
              </Button>
            ) : null}
          </>
        }
      />
    </div>
  );
}
