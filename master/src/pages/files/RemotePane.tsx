//! 远端栏视图：目录导航、多选表格与分页。
//!
//! 只接收 `useRemotePane` 的状态；命令下发与事件等待都在 hook 里，
//! 视图保持纯渲染，便于与本地栏使用同一套表格样式。

import type { FormEvent, MouseEvent } from "react";

import { IconFile, IconFolder, IconWarning } from "../../components/icons.tsx";
import { Pager } from "../../components/Pager.tsx";
import { joinRemotePath, parentRemotePath } from "./remoteListing.ts";
import type { RemoteEntry } from "./types.ts";
import type { RemotePaneState } from "./useRemotePane.ts";

/** 远端栏入参：整份 hook 状态 + 当前会话 id。 */
export interface RemotePaneProps {
  /** 由 `useRemotePane` 产出的状态与动作。 */
  pane: RemotePaneState;
  /** 目标会话 id；空串表示未选择会话，表格显示占位文案。 */
  agentId: string;
}

/** 复选框点击不触发整行的普通单击选择。 */
function stopRowClick(event: MouseEvent<HTMLInputElement>): void {
  event.stopPropagation();
}

/** 远端栏。 */
export function RemotePane({ pane, agentId }: RemotePaneProps) {
  const {
    listing,
    loading,
    error,
    pathInput,
    setPathInput,
    entries,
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
  const selectedOnPage = files.filter((entry) => selected.has(entry.name)).length;
  const allSelected = files.length > 0 && selectedOnPage === files.length;
  const partiallySelected = selectedOnPage > 0 && selectedOnPage < files.length;

  /** 路径表单提交：空输入回落到当前系统根目录。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    load(pathInput);
  };

  /** 双击目录进入下一层；文件名含分号时命令会拒绝，错误由 hook 展示。 */
  const openDirectory = (entry: RemoteEntry) => {
    if (!entry.isDir) return;
    load(joinRemotePath(listing?.path ?? pathInput, entry.name));
  };

  return (
    <section className="files-card" aria-label="远端文件">
      <header className="files-card-head">
        <span className="files-card-title">
          <IconFolder className="i-13" /> 远端
        </span>
        <span className="files-card-path mono" title={listing?.path ?? pathInput}>
          {listing?.path ?? (pathInput || "未选择会话")}
        </span>
      </header>

      <div className="files-toolbar">
        <button
          type="button"
          className="btn btn-soft"
          onClick={() => load(parentRemotePath(listing?.path ?? pathInput))}
          disabled={!agentId || loading}
        >
          上级
        </button>
        <form className="files-path-form" onSubmit={handleSubmit}>
          <input
            className="files-path-input mono"
            value={pathInput}
            onChange={(event) => setPathInput(event.target.value)}
            aria-label="远端目录路径"
            spellCheck={false}
            disabled={!agentId}
          />
          <button type="submit" className="btn btn-soft" disabled={!agentId || loading}>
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
        {!agentId ? (
          <div className="files-state">请选择目标会话</div>
        ) : loading && !listing ? (
          <div className="files-state" role="status">
            <span className="task-spinner" aria-hidden="true" />
            <span>正在读取远端目录…</span>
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
                    aria-label="全选远端文件"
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
              {pageEntries.map((entry: RemoteEntry) => (
                <tr
                  key={entry.name}
                  className={[
                    "files-row",
                    entry.isDir ? "is-dir" : "",
                    selected.has(entry.name) ? "is-selected" : "",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                  onClick={(event) => onRowClick(entry, event)}
                  onDoubleClick={() => openDirectory(entry)}
                  title={entry.name}
                >
                  <td className="col-check">
                    <input
                      type="checkbox"
                      className="files-check"
                      aria-label={`选择 ${entry.name}`}
                      checked={selected.has(entry.name)}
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
                  <td className="col-size mono">{entry.isDir ? "—" : entry.size || "—"}</td>
                  <td className="col-time mono">{entry.modified || "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <div className="files-card-foot">
        <Pager
          total={entries.length}
          limit={pager.limit}
          offset={pager.offset}
          disabled={!agentId || loading}
          onOffsetChange={pager.setOffset}
          onLimitChange={pager.setLimit}
        />
      </div>
    </section>
  );
}