//! 本地栏视图：目录导航、多选表格与分页。
//!
//! 只接收 `useLocalPane` 的状态，不发命令、不读全局 store；
//! 这样本地栏可以在任何布局里复用，也便于后续做懒加载。

import type { FormEvent, MouseEvent } from "react";

import { IconFile, IconFolder, IconWarning } from "../../components/icons.tsx";
import { Pager } from "../../components/Pager.tsx";
import { formatBytes } from "../../lib/payloadFormat.ts";
import { formatLocalTime } from "./format.ts";
import type { LocalEntry } from "./types.ts";
import type { LocalPaneState } from "./useLocalPane.ts";

/** 本地栏入参：整份 hook 状态。 */
export interface LocalPaneProps {
  /** 由 `useLocalPane` 产出的状态与动作。 */
  pane: LocalPaneState;
}

/** 单选复选框的点击不应触发行的普通单击选择。 */
function stopRowClick(event: MouseEvent<HTMLInputElement>): void {
  event.stopPropagation();
}

/** 本地栏。 */
export function LocalPane({ pane }: LocalPaneProps) {
  const {
    listing,
    loading,
    error,
    pathInput,
    setPathInput,
    pageEntries,
    pager,
    selected,
    files,
    load,
    reload,
    onRowClick,
    toggleRow,
    toggleAll,
  } = pane;

  // 全选框的勾选态与半选态都由「当前页已选文件数」推导。
  const selectedOnPage = files.filter((entry) => selected.has(entry.path)).length;
  const allSelected = files.length > 0 && selectedOnPage === files.length;
  const partiallySelected = selectedOnPage > 0 && selectedOnPage < files.length;

  /** 路径表单提交：空输入等同于「回到默认目录」。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    load(pathInput.trim() || undefined);
  };

  return (
    <section className="files-card" aria-label="本地文件">
      <header className="files-card-head">
        <span className="files-card-title">
          <IconFile className="i-13" /> 本地
        </span>
        <span className="files-card-path mono" title={listing?.path ?? ""}>
          {listing?.path ?? "读取中…"}
        </span>
      </header>

      <div className="files-toolbar">
        <button
          type="button"
          className="btn btn-soft"
          onClick={() => {
            if (listing?.parent) load(listing.parent);
          }}
          disabled={!listing?.parent || loading}
        >
          上级
        </button>
        <form className="files-path-form" onSubmit={handleSubmit}>
          <input
            className="files-path-input mono"
            value={pathInput}
            onChange={(event) => setPathInput(event.target.value)}
            aria-label="本地目录路径"
            spellCheck={false}
          />
          <button type="submit" className="btn btn-soft" disabled={loading}>
            前往
          </button>
        </form>
      </div>

      {error ? (
        <div className="files-alert" role="alert">
          <IconWarning className="i-13" />
          <span>{error}</span>
          <button type="button" className="btn btn-soft" onClick={reload}>
            重试
          </button>
        </div>
      ) : null}

      <div className="files-list">
        {loading && !listing ? (
          <div className="files-state" role="status">
            <span className="task-spinner" aria-hidden="true" />
            <span>正在读取本地目录…</span>
          </div>
        ) : pageEntries.length === 0 ? (
          <div className="files-state">{error ? "目录读取失败" : "此目录为空"}</div>
        ) : (
          <table className="files-table">
            <thead>
              <tr>
                <th className="col-check">
                  <input
                    type="checkbox"
                    className="files-check"
                    aria-label="全选本地文件"
                    checked={allSelected}
                    ref={(node) => {
                      if (node) node.indeterminate = partiallySelected;
                    }}
                    onChange={toggleAll}
                  />
                </th>
                <th className="col-name">名称</th>
                <th className="col-size">大小</th>
                <th className="col-time">修改时间</th>
              </tr>
            </thead>
            <tbody>
              {pageEntries.map((entry: LocalEntry) => (
                <tr
                  key={entry.path}
                  className={[
                    "files-row",
                    entry.isDir ? "is-dir" : "",
                    selected.has(entry.path) ? "is-selected" : "",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                  onClick={(event) => onRowClick(entry, event)}
                  onDoubleClick={() => {
                    if (entry.isDir) load(entry.path);
                  }}
                  title={entry.path}
                >
                  <td className="col-check">
                    <input
                      type="checkbox"
                      className="files-check"
                      aria-label={`选择 ${entry.name}`}
                      checked={selected.has(entry.path)}
                      onClick={stopRowClick}
                      onChange={() => toggleRow(entry)}
                    />
                  </td>
                  <td className="col-name">
                    <span className="files-name">
                      {entry.isDir ? <IconFolder className="i-13" /> : <IconFile className="i-13" />}
                      <span className="files-name-text">{entry.name}</span>
                    </span>
                  </td>
                  <td className="col-size mono">{entry.isDir ? "—" : formatBytes(entry.size)}</td>
                  <td className="col-time mono">{formatLocalTime(entry.modifiedMs)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <div className="files-card-foot">
        <Pager
          total={pane.entries.length}
          limit={pager.limit}
          offset={pager.offset}
          disabled={loading}
          onOffsetChange={pager.setOffset}
          onLimitChange={pager.setLimit}
        />
      </div>
    </section>
  );
}