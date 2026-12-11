// 统一远端文件浏览器组件（WP-3.3 / WP-4.2 共用）：
// 工具栏 + 可排序表头 + 路径面包屑 + 文件列表 + 传输进度条，全部使用 shadcn/ui 原语。
import { useMemo, useState, type ReactNode } from "react";
import {
  ArrowDown,
  ArrowUp,
  ChevronRight,
  File as FileIcon,
  Folder,
  RefreshCw,
} from "lucide-react";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "../ui/table";
import { formatBytes } from "../../lib/payloadFormat";
import {
  EXPLORER_EMPTY_CELL,
  buildPathCrumbs,
  formatExplorerModified,
  sortAndFilterFileEntries,
  type FileSortDir,
  type FileSortKey,
  type RemoteFileEntry,
} from "../../lib/remoteFileExplorer";

/** 传输进度展示形态。 */
export interface ExplorerProgress {
  done: number;
  total: number;
  label?: string;
}

export interface RemoteFileExplorerProps {
  /** 当前目录路径（兼容 POSIX 与 Windows 路径）。 */
  path: string;
  /** 目录条目列表。 */
  entries: readonly RemoteFileEntry[];
  /** 是否正在加载目录。 */
  loading: boolean;
  /** 当前选中的条目 id 集合（支持单选与多选）。 */
  selectedIds: ReadonlySet<string>;
  /** 是否允许返回上级目录。 */
  canGoUp: boolean;
  /** 错误提示文案；非空时展示在列表上方。 */
  error?: string | null;
  /** 刷新当前目录。 */
  onRefresh: () => void;
  /** 返回上级目录。 */
  onGoUp: () => void;
  /** 点击面包屑跳转到指定目录。 */
  onNavigate: (path: string) => void;
  /** 点击选中行（第二个参数表示是否按住了 Ctrl/Meta 多选）。 */
  onSelect: (entry: RemoteFileEntry, multi: boolean) => void;
  /** 双击条目（通常用于进入目录或触发默认打开）。 */
  onOpen: (entry: RemoteFileEntry) => void;
  /** 协议专属工具栏按钮（例如 SFTP 新建/重命名/编辑/删除，或 Agent 路径跳转/上传下载）。 */
  toolbarActions?: ReactNode;
  /** 可选传输进度条。 */
  progress?: ExplorerProgress | null;
  /** 取消传输回调；不传则进度条不显示可点取消按钮。 */
  onCancelProgress?: () => void;
  /** 空目录提示文案。 */
  emptyText?: string;
}

/** 统一远端文件浏览器主体。 */
export function RemoteFileExplorer({
  path,
  entries,
  loading,
  selectedIds,
  canGoUp,
  error,
  onRefresh,
  onGoUp,
  onNavigate,
  onSelect,
  onOpen,
  toolbarActions,
  progress,
  onCancelProgress,
  emptyText = "当前目录为空",
}: RemoteFileExplorerProps) {
  const [filterText, setFilterText] = useState("");
  const [sortKey, setSortKey] = useState<FileSortKey>("name");
  const [sortDir, setSortDir] = useState<FileSortDir>("asc");

  const crumbs = useMemo(() => buildPathCrumbs(path), [path]);
  const visibleEntries = useMemo(
    () => sortAndFilterFileEntries(entries, filterText, sortKey, sortDir),
    [entries, filterText, sortDir, sortKey],
  );

  const toggleSort = (key: FileSortKey) => {
    if (sortKey === key) {
      setSortDir((prev) => (prev === "asc" ? "desc" : "asc"));
    } else {
      setSortKey(key);
      setSortDir("asc");
    }
  };

  const renderSortIcon = (key: FileSortKey) => {
    if (sortKey !== key) return null;
    return sortDir === "asc" ? (
      <ArrowUp className="ml-1 inline size-3" aria-hidden="true" />
    ) : (
      <ArrowDown className="ml-1 inline size-3" aria-hidden="true" />
    );
  };

  const percent =
    progress == null
      ? 0
      : progress.total > 0
        ? Math.min(100, Math.round((progress.done / progress.total) * 100))
        : 100;

  return (
    <div className="sftp-root">
      <div className="sftp-toolbar">
        <Button size="sm" variant="soft" onClick={onRefresh} disabled={loading}>
          <RefreshCw className={loading ? "size-3.5 animate-spin" : "size-3.5"} />
          刷新
        </Button>
        <Button size="sm" variant="soft" onClick={onGoUp} disabled={loading || !canGoUp}>
          <ArrowUp className="size-3.5" />
          上级
        </Button>
        {toolbarActions}
        <div className="ml-auto flex items-center">
          <Input
            value={filterText}
            onChange={(event) => setFilterText(event.target.value)}
            placeholder="过滤文件名…"
            aria-label="过滤文件名"
            className="h-7 w-40 text-xs"
          />
        </div>
      </div>

      {crumbs.length > 0 && (
        <div className="sftp-crumbs" aria-label="当前路径">
          {crumbs.map((crumb, index) => (
            <span className="sftp-crumb" key={crumb.path}>
              {index > 0 && <ChevronRight className="sftp-crumb-sep" aria-hidden="true" />}
              <Button
                size="sm"
                variant="link"
                className="sftp-crumb-btn"
                onClick={() => onNavigate(crumb.path)}
              >
                {crumb.label}
              </Button>
            </span>
          ))}
        </div>
      )}

      {error && (
        <div className="px-3 py-1.5 text-xs text-[var(--danger)]" role="alert">
          {error}
        </div>
      )}

      <div className="sftp-body">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 px-1 text-xs font-medium"
                  onClick={() => toggleSort("name")}
                >
                  名称{renderSortIcon("name")}
                </Button>
              </TableHead>
              <TableHead className="sftp-num">
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 px-1 text-xs font-medium"
                  onClick={() => toggleSort("size")}
                >
                  大小{renderSortIcon("size")}
                </Button>
              </TableHead>
              <TableHead>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 px-1 text-xs font-medium"
                  onClick={() => toggleSort("modified")}
                >
                  修改时间{renderSortIcon("modified")}
                </Button>
              </TableHead>
              <TableHead>类型</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {visibleEntries.map((entry) => (
              <TableRow
                key={entry.id}
                className="sftp-row"
                data-state={selectedIds.has(entry.id) ? "selected" : undefined}
                onClick={(event) => onSelect(entry, event.ctrlKey || event.metaKey)}
                onDoubleClick={() => onOpen(entry)}
              >
                <TableCell>
                  <span className="sftp-name">
                    {entry.isDir ? (
                      <Folder className="sftp-icon" aria-hidden="true" />
                    ) : (
                      <FileIcon className="sftp-icon" aria-hidden="true" />
                    )}
                    {entry.name}
                  </span>
                </TableCell>
                <TableCell className="sftp-num">
                  {entry.isDir
                    ? EXPLORER_EMPTY_CELL
                    : entry.sizeText
                      ? entry.sizeText
                      : formatBytes(entry.size)}
                </TableCell>
                <TableCell>{formatExplorerModified(entry.modifiedUnixMs, entry.modifiedText)}</TableCell>
                <TableCell>{entry.isDir ? "目录" : "文件"}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
        {visibleEntries.length === 0 && (
          <p className="sftp-empty">
            {loading
              ? "正在读取目录…"
              : filterText.trim().length > 0
                ? "没有匹配过滤条件的文件"
                : emptyText}
          </p>
        )}
      </div>

      {progress && (
        <div className="sftp-progress" role="status" aria-live="polite">
          <span className="sftp-progress-text">
            {progress.label ??
              `已传 ${formatBytes(progress.done)} / 总 ${formatBytes(progress.total)}（${percent}%）`}
          </span>
          <div className="sftp-progress-track">
            <div className="sftp-progress-fill" style={{ width: `${percent}%` }} />
          </div>
          {onCancelProgress && (
            <Button size="sm" variant="ghost" onClick={onCancelProgress}>
              取消
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
