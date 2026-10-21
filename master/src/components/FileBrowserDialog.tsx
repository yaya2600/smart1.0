// 文件浏览弹窗：真实下发 `CommandFs / Dir` 并解析 agent 回包。
//
// 数据来源与进程列表一致：`POST /api/v1/agents/{id}/task` 下发目录命令，
// 再按游标轮询 `GET /api/v1/agents/{id}/output`。这里不读取任何前端演示数据。
// 目录读取超过 20 秒没有回包时明确提示失败，避免把「agent 没响应」显示成空目录。
import { useEffect, useState, type FormEvent } from "react";
import {
  describeAgentTaskError,
  joinRemotePath,
  parentRemotePath,
  runFileList,
  TASK_TIMEOUT_MS,
  type DirectoryEntry,
  type DirectoryListing,
} from "../lib/sessionActions";
import { IconClose, IconFile, IconFolder, IconInbox, IconWarning } from "./icons";

/** 超时秒数：只用于界面文案，避免在 JSX 里写魔数。 */
const TASK_TIMEOUT_SECONDS = TASK_TIMEOUT_MS / 1000;

/**
 * 按目标操作系统选择初始目录。
 *
 * Windows 从盘符根开始，其余平台从 POSIX 根开始；两者都是 agent 一定能
 * 解析的绝对路径，不依赖 agent 当前工作目录。
 */
function defaultRemotePath(os: string): string {
  return /windows/i.test(os) ? "C:\\" : "/";
}

/** 文件浏览弹窗入参。 */
export interface FileBrowserDialogProps {
  /** 目标 agent 的 8 位短 id */
  agentId: string;
  /** 主机名，用于标题副文案 */
  host: string;
  /** 操作系统描述，用于决定初始路径 */
  os: string;
  /** 关闭弹窗 */
  onClose: () => void;
}

/** 文件浏览弹窗。 */
export function FileBrowserDialog({ agentId, host, os, onClose }: FileBrowserDialogProps) {
  // 初始路径只在首次挂载时计算，后续用户导航不再被 os 变化重置
  const [initialPath] = useState(() => defaultRemotePath(os));
  // 当前已成功读取的目录；null 表示还没有成功结果
  const [currentPath, setCurrentPath] = useState(initialPath);
  // 地址栏输入值；用户编辑后按「前往」才生效
  const [pathInput, setPathInput] = useState(initialPath);
  // 本次请求的目标路径；与 requestSeq 一起触发生效
  const [requestedPath, setRequestedPath] = useState(initialPath);
  // 请求序号：同一路径点「刷新」时也能重新触发 effect
  const [requestSeq, setRequestSeq] = useState(0);
  // 解析后的目录内容
  const [listing, setListing] = useState<DirectoryListing | null>(null);
  // 读取失败文案；超时、HTTP 错误都统一翻译成中文
  const [error, setError] = useState<string | null>(null);
  // 是否正在等待 agent 回包
  const [loading, setLoading] = useState(true);

  /**
   * 导航到指定路径。
   *
   * 空输入回落到初始目录，避免把空串发给 agent；路径含分号时
   * `runFileList` 会抛出明确错误，由统一错误态展示。
   */
  const navigate = (path: string) => {
    const next = path.trim() || initialPath;
    setPathInput(next);
    setRequestedPath(next);
    setRequestSeq((value) => value + 1);
  };

  // 目标路径或刷新序号变化时读取一次目录；卸载后忽略迟到的响应。
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setListing(null);

    void runFileList(agentId, requestedPath)
      .then((nextListing) => {
        if (cancelled) return;
        setListing(nextListing);
        // 服务端回报的绝对路径优先；没有回报时保留用户输入。
        const resolved = nextListing.path?.trim() || requestedPath;
        setCurrentPath(resolved);
        setPathInput(resolved);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setError(describeAgentTaskError(reason));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [agentId, requestedPath, requestSeq]);

  // Esc 关闭弹窗；读取中也可以关闭，后台请求会被 cancelled 标记丢弃。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  // 表单提交：地址栏回车等同于点「前往」。
  const submitPath = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    navigate(pathInput);
  };

  // 双击目录进入下一级；文件暂不提供下载入口。
  const openEntry = (entry: DirectoryEntry) => {
    if (!entry.isDir) return;
    navigate(joinRemotePath(currentPath, entry.name));
  };

  const entries = listing?.entries ?? [];

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        className="dialog file-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="fileBrowserTitle"
        aria-busy={loading}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconFolder className="i-16" />
            </span>
            <div>
              <h2 id="fileBrowserTitle">文件浏览</h2>
              <p>
                <span className="mono">{agentId}</span> · {host} · 实时读取 agent 文件系统
              </p>
            </div>
          </div>
          <button type="button" className="icon-btn" aria-label="关闭文件浏览" onClick={onClose}>
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="task-body">
          <div className="file-toolbar">
            <button
              type="button"
              className="btn btn-soft file-toolbar-btn"
              onClick={() => navigate(parentRemotePath(currentPath))}
              disabled={loading}
            >
              上级
            </button>
            <form className="file-path-form" onSubmit={submitPath}>
              <input
                className="file-path-input mono"
                value={pathInput}
                onChange={(event) => setPathInput(event.target.value)}
                aria-label="远程目录路径"
                spellCheck={false}
                disabled={loading}
              />
              <button type="submit" className="btn btn-soft file-toolbar-btn" disabled={loading}>
                前往
              </button>
            </form>
            <button
              type="button"
              className="btn btn-soft file-toolbar-btn"
              onClick={() => navigate(currentPath)}
              disabled={loading}
            >
              刷新
            </button>
          </div>

          {loading ? (
            <div className="task-state" role="status">
              <span className="task-spinner" aria-hidden="true" />
              <h3>正在读取目录…</h3>
              <p>
                已请求 <span className="mono">{requestedPath}</span>，等待 agent 回应，最长{" "}
                {TASK_TIMEOUT_SECONDS} 秒。
              </p>
            </div>
          ) : error ? (
            <div className="task-state is-error" role="alert">
              <span className="task-state-icon" aria-hidden="true">
                <IconWarning className="i-20" />
              </span>
              <h3>目录读取失败</h3>
              <p>{error}</p>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => navigate(requestedPath)}
              >
                重新读取
              </button>
            </div>
          ) : entries.length === 0 ? (
            <div className="task-state">
              <span className="task-state-icon" aria-hidden="true">
                <IconInbox className="i-20" />
              </span>
              <h3>目录为空</h3>
              <p>agent 已回包，但该目录没有文件或子目录。</p>
            </div>
          ) : (
            <div className="task-table-wrap">
              <table className="task-table file-table">
                <thead>
                  <tr>
                    <th className="col-file-name">名称</th>
                    <th className="col-file-type">类型</th>
                    <th className="col-file-size">大小</th>
                    <th className="col-file-modified">修改时间</th>
                  </tr>
                </thead>
                <tbody>
                  {entries.map((entry) => (
                    <tr
                      key={entry.name}
                      className={entry.isDir ? "is-dir" : undefined}
                      onDoubleClick={() => openEntry(entry)}
                      title={entry.isDir ? "双击进入目录" : entry.name}
                    >
                      <td className="col-file-name">
                        {entry.isDir ? (
                          <button
                            type="button"
                            className="file-name-btn"
                            onClick={() => openEntry(entry)}
                          >
                            <IconFolder className="i-14" />
                            {entry.name}
                          </button>
                        ) : (
                          <span className="file-name">
                            <IconFile className="i-14" />
                            {entry.name}
                          </span>
                        )}
                      </td>
                      <td className="col-file-type">{entry.isDir ? "目录" : "文件"}</td>
                      <td className="col-file-size mono">{entry.isDir ? "—" : entry.size || "—"}</td>
                      <td className="col-file-modified mono">{entry.modified}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </div>

        <div className="dialog-foot task-foot">
          <span className="task-foot-meta">
            {loading
              ? "读取中…"
              : error
                ? "读取失败"
                : `共 ${entries.length} 项 · ${currentPath}`}
          </span>
          <div className="task-foot-actions">
            <button type="button" className="btn btn-soft" onClick={onClose}>
              关闭
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}