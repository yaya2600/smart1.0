//! 统一文件列表表格：本地栏与远端栏共用同一套表头、排序图标与行样式。
//!
//! 拆成独立组件的目的：旧 FileBrowser / SftpBrowser 各自维护一份几乎相同的表格
//! DOM 与 className，合并后由这里统一产出，避免列表样式再次分叉。

import type { MouseEvent } from "react";
import { ArrowDown, ArrowUp, File as FileIcon, Folder } from "lucide-react";

import type { BrowserEntry, EntryView, SortKey, SortState } from "./types.ts";

/** 表格入参。 */
export interface BrowserTableProps<TEntry extends BrowserEntry> {
  /** 当前可见（已排序筛选）的条目。 */
  entries: readonly TEntry[];
  /** 条目视图访问器。 */
  view: EntryView<TEntry>;
  /** 已选中的选区键集合。 */
  selected: ReadonlySet<string>;
  /** 当前排序状态。 */
  sort: SortState;
  /** 点击表头切换排序。 */
  onToggleSort: (key: SortKey) => void;
  /** 单击行（支持 Ctrl / Shift 多选）。 */
  onRowClick: (entry: TEntry, event: MouseEvent<HTMLTableRowElement>) => void;
  /** 双击行。 */
  onRowDoubleClick: (entry: TEntry) => void;
  /** 右键行。 */
  onRowContextMenu: (entry: TEntry, event: MouseEvent<HTMLElement>) => void;
}

/** 表头排序图标：非当前排序列不显示。 */
function SortIcon({ sort, column }: { sort: SortState; column: SortKey }) {
  if (sort.key !== column) return null;
  return sort.dir === "asc" ? (
    <ArrowUp className="sftp-sort-icon" aria-hidden="true" />
  ) : (
    <ArrowDown className="sftp-sort-icon" aria-hidden="true" />
  );
}

/** 通用文件表格。 */
export function BrowserTable<TEntry extends BrowserEntry>({
  entries,
  view,
  selected,
  sort,
  onToggleSort,
  onRowClick,
  onRowDoubleClick,
  onRowContextMenu,
}: BrowserTableProps<TEntry>) {
  return (
    <table className="sftp-table">
      <thead>
        <tr>
          <th className="sftp-col-name" onClick={() => onToggleSort("name")}>
            名称
            <SortIcon sort={sort} column="name" />
          </th>
          <th className="sftp-col-size" onClick={() => onToggleSort("size")}>
            大小
            <SortIcon sort={sort} column="size" />
          </th>
          <th className="sftp-col-time" onClick={() => onToggleSort("modified")}>
            修改时间
            <SortIcon sort={sort} column="modified" />
          </th>
        </tr>
      </thead>
      <tbody>
        {entries.map((entry) => {
          const key = view.key(entry);
          const isSelected = selected.has(key);
          return (
            <tr
              key={key}
              className={`sftp-row${isSelected ? " is-selected" : ""}${entry.isDir ? " is-dir" : ""}`}
              onClick={(event) => onRowClick(entry, event)}
              onDoubleClick={() => onRowDoubleClick(entry)}
              onContextMenu={(event) => onRowContextMenu(entry, event)}
              title={view.path(entry)}
            >
              <td className="sftp-col-name">
                <span className="sftp-name">
                  {entry.isDir ? (
                    <Folder className="sftp-icon is-dir" aria-hidden="true" />
                  ) : (
                    <FileIcon className="sftp-icon" aria-hidden="true" />
                  )}
                  <span className="sftp-name-text">{entry.name}</span>
                </span>
              </td>
              <td className="sftp-col-size">{view.sizeText(entry)}</td>
              <td className="sftp-col-time">{view.modifiedText(entry)}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
