// 抓取结果表格：7 列精简版（勾选 / 名称 / 类型 / Agent / 大小 / 抓取时间 / 操作）。
//
// 选区口径：行首复选框负责批量选择，行本身负责打开详情抽屉，两者互不干扰。
import { Download, FileText, Image, KeyRound, Trash2 } from "lucide-react";
import { IconInbox } from "../../components/icons";
import { Badge, type BadgeTone } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { Checkbox } from "../../components/ui/checkbox";
import { EmptyState } from "../../components/ui/empty-state";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "../../components/ui/table";
import { formatBytes } from "../../lib/payloadFormat";
import { formatDateTime } from "../../lib/timeFormat";
import { kindLabel, type LootItem } from "../../lib/lootApi";
import { cn } from "../../lib/utils";
import { LOOT_COLUMNS, kindClass } from "./lootView";

/** 组件入参：全部来自 Loot 页的 state 与回调。 */
export interface LootTableProps {
  /** 当前页待渲染的条目（已经过名称过滤） */
  rows: LootItem[];
  /** 正在展示详情的条目 id；null 表示抽屉关闭 */
  selectedId: number | null;
  /** 批量选中的条目 id 集合（字符串化的 loot 主键） */
  selectedIds: ReadonlySet<string>;
  /** 是否正在加载 */
  loading: boolean;
  /** 点击行：打开详情抽屉 */
  onOpen: (item: LootItem) => void;
  /** 勾选单行：ctrl 切换、shift 区间连选 */
  onToggle: (key: string, ctrl: boolean, shift: boolean) => void;
  /** 表头全选框 */
  onToggleAll: () => void;
  /** 行内删除 */
  onDelete: (item: LootItem) => void;
  /** 行内另存 */
  onSave: (item: LootItem) => void;
  /** 空态手动重新取数 */
  onRefresh: () => void;
}

/** 抓取类型 → 徽章色调。 */
function lootKindTone(kind: string): BadgeTone {
  switch (kindClass(kind)) {
    case "screenshot":
      return "info";
    case "download":
      return "success";
    case "credential":
    case "keylog":
      return "warning";
    case "hash":
      return "danger";
    case "other":
      return "muted";
    default:
      return "neutral";
  }
}

/** 抓取类型 → 轻量单色图标。 */
function LootKindIcon({ kind }: { kind: string }) {
  switch (kindClass(kind)) {
    case "screenshot":
      return <Image className="size-3.5 shrink-0 text-text-3" aria-hidden="true" />;
    case "credential":
    case "hash":
    case "keylog":
      return <KeyRound className="size-3.5 shrink-0 text-text-3" aria-hidden="true" />;
    default:
      return <FileText className="size-3.5 shrink-0 text-text-3" aria-hidden="true" />;
  }
}

/** 抓取结果表格。 */
export function LootTable({
  rows,
  selectedId,
  selectedIds,
  loading,
  onOpen,
  onToggle,
  onToggleAll,
  onDelete,
  onSave,
  onRefresh,
}: LootTableProps) {
  const isEmpty = rows.length === 0;
  const allChecked = rows.length > 0 && selectedIds.size === rows.length;
  const someChecked = selectedIds.size > 0 && selectedIds.size < rows.length;

  return (
    <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
      <Table className="session-table loot-table">
        <TableHeader>
          <TableRow>
            {LOOT_COLUMNS.map((column) => {
              if (column.className === "col-select") {
                return (
                  <TableHead key={column.className} className={column.className}>
                    <Checkbox
                      aria-label="全选当前页"
                      checked={allChecked ? true : someChecked ? "indeterminate" : false}
                      disabled={isEmpty}
                      onCheckedChange={() => onToggleAll()}
                    />
                  </TableHead>
                );
              }
              return (
                <TableHead
                  key={column.className}
                  className={cn(column.className, column.align === "right" && "text-right")}
                >
                  {column.label}
                </TableHead>
              );
            })}
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((item) => {
            const picked = selectedIds.has(String(item.id));
            return (
              <TableRow
                key={item.id}
                className={cn(
                  "loot-row group",
                  item.id === selectedId && "is-open",
                  picked && "is-picked",
                )}
                onClick={() => onOpen(item)}
              >
                <TableCell className="col-select">
                  <Checkbox
                    aria-label={`选择抓取结果 ${item.id}`}
                    checked={picked}
                    onClick={(event) => {
                      event.stopPropagation();
                      onToggle(String(item.id), event.ctrlKey || event.metaKey, event.shiftKey);
                    }}
                  />
                </TableCell>
                <TableCell className="col-name" title={`${item.filePath || item.name} (#${item.id})`}>
                  <div className="flex items-center gap-1.5 min-w-0">
                    <LootKindIcon kind={item.kind} />
                    <span className="truncate font-medium text-text">{item.name}</span>
                  </div>
                </TableCell>
                <TableCell className="col-kind">
                  <Badge tone={lootKindTone(item.kind)}>{kindLabel(item.kind)}</Badge>
                </TableCell>
                <TableCell className="mono col-agent text-xs text-text-2" title={item.agentId}>
                  {item.agentId}
                </TableCell>
                <TableCell className="mono col-size text-right text-xs tabular-nums text-text-2">
                  {formatBytes(item.sizeBytes)}
                </TableCell>
                <TableCell className="mono col-time text-right text-xs tabular-nums text-text-3">
                  {formatDateTime(item.capturedAt)}
                </TableCell>
                <TableCell className="col-actions text-right">
                  <div className="inline-flex items-center justify-end gap-0.5 opacity-70 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                    <Button
                      type="button"
                      size="icon-sm"
                      variant="ghost"
                      className="size-7 text-text-2 hover:text-primary"
                      title="另存到下载目录"
                      aria-label={`另存 ${item.name}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        onSave(item);
                      }}
                    >
                      <Download className="size-3.5" />
                    </Button>
                    <Button
                      type="button"
                      size="icon-sm"
                      variant="ghost"
                      className="size-7 text-text-3 hover:bg-danger-soft hover:text-danger"
                      title="删除这条抓取结果"
                      aria-label={`删除 ${item.name}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        onDelete(item);
                      }}
                    >
                      <Trash2 className="size-3.5" />
                    </Button>
                  </div>
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>

      <EmptyState
        table
        icon={<IconInbox className="i-20" />}
        title={loading ? "正在加载抓取结果" : "暂无抓取结果"}
        description={
          loading
            ? "正在向 core 读取 loot 索引，稍候即可浏览。"
            : "Agent 回传的下载文件与凭据会按抓取时间列在这里。"
        }
        actions={
          loading ? undefined : (
            <Button variant="soft" size="sm" type="button" onClick={onRefresh}>
              刷新列表
            </Button>
          )
        }
      />
    </div>
  );
}
