// 进程列表弹窗：真实下发 `ps` 命令并解析 agent 回包。
//
// 数据来源是 teamserver 的 `POST /agents/{id}/task` + `GET /agents/{id}/output`，
// 不读取任何前端演示数据。等待期间显示明确的加载态；超过 20 秒没有回包时
// 提示「agent 未响应」，让操作员区分「没有进程」和「命令没送达」。
import { useEffect, useState } from "react";
import {
  describeAgentTaskError,
  runProcessList,
  TASK_TIMEOUT_MS,
  type ProcessRow,
} from "../lib/sessionActions";
import { IconClose, IconInbox, IconList, IconWarning } from "./icons";
import { Pager } from "./Pager";
import { useClientPager } from "../lib/useClientPager";

/** 超时秒数：只用于界面文案，避免在 JSX 里写魔数。 */
const TASK_TIMEOUT_SECONDS = TASK_TIMEOUT_MS / 1000;

/** 尚未拿到进程数据时复用同一个空数组，避免每轮渲染都生成新引用。 */
const EMPTY_PROCESS_ROWS: ProcessRow[] = [];

/** 进程列表弹窗入参。 */
export interface ProcessListDialogProps {
  /** 目标 agent 的 8 位短 id */
  agentId: string;
  /** 主机名，用于标题副文案 */
  host: string;
  /** 关闭弹窗 */
  onClose: () => void;
}

/** 进程列表弹窗。挂载即下发任务，关闭后不再写状态。 */
export function ProcessListDialog({ agentId, host, onClose }: ProcessListDialogProps) {
  // 当前解析出的进程行；null 表示尚未成功返回
  const [rows, setRows] = useState<ProcessRow[] | null>(null);
  // 请求错误文案；超时、HTTP 错误都统一翻译成中文
  const [error, setError] = useState<string | null>(null);
  // 是否正在等待 agent 回包
  const [loading, setLoading] = useState(true);
  // 重试计数：递增一次就重新触发 effect
  const [reloadToken, setReloadToken] = useState(0);
  // 进程表可能上百行，弹窗内分页展示，避免一次撑满屏幕。
  const pager = useClientPager(rows ?? EMPTY_PROCESS_ROWS);

  // 挂载与重试时读取一次进程列表；卸载后忽略迟到的响应。
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setRows(null);

    void runProcessList(agentId)
      .then((nextRows) => {
        if (!cancelled) setRows(nextRows);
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
  }, [agentId, reloadToken]);

  // Esc 关闭弹窗；加载中也可以关闭，后台请求会被 cancelled 标记丢弃。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        className="dialog task-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="processListTitle"
        aria-busy={loading}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconList className="i-16" />
            </span>
            <div>
              <h2 id="processListTitle">进程列表</h2>
              <p>
                <span className="mono">{agentId}</span> · {host} · 实时读取 agent 进程表
              </p>
            </div>
          </div>
          <button type="button" className="icon-btn" aria-label="关闭进程列表" onClick={onClose}>
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="task-body">
          {loading ? (
            <div className="task-state" role="status">
              <span className="task-spinner" aria-hidden="true" />
              <h3>正在读取进程列表…</h3>
              <p>已下发 ps 命令，等待 agent 回应，最长 {TASK_TIMEOUT_SECONDS} 秒。</p>
            </div>
          ) : error ? (
            <div className="task-state is-error" role="alert">
              <span className="task-state-icon" aria-hidden="true">
                <IconWarning className="i-20" />
              </span>
              <h3>进程列表读取失败</h3>
              <p>{error}</p>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => setReloadToken((value) => value + 1)}
              >
                重新读取
              </button>
            </div>
          ) : rows && rows.length === 0 ? (
            <div className="task-state">
              <span className="task-state-icon" aria-hidden="true">
                <IconInbox className="i-20" />
              </span>
              <h3>没有返回进程数据</h3>
              <p>agent 已回包，但输出里没有可解析的进程行。请确认目标平台支持 ps 命令。</p>
            </div>
          ) : (
            <div className="task-table-wrap">
              <table className="task-table process-table">
                <thead>
                  <tr>
                    <th className="col-name">名称</th>
                    <th className="col-pid">PID</th>
                    <th className="col-ppid">PPID</th>
                    <th className="col-session">会话</th>
                    <th className="col-arch">架构</th>
                    <th className="col-threads">线程</th>
                    <th className="col-user">用户</th>
                  </tr>
                </thead>
                <tbody>
                  {pager.slice.map((row) => (
                    <tr key={`${row.pid}-${row.name}`}>
                      <td className="col-name mono" title={row.name}>{row.name}</td>
                      <td className="col-pid mono">{row.pid}</td>
                      <td className="col-ppid mono">{row.ppid}</td>
                      <td className="col-session mono">{row.session}</td>
                      <td className="col-arch">{row.arch || "—"}</td>
                      <td className="col-threads mono">{row.threads}</td>
                      <td className="col-user" title={row.user || undefined}>{row.user || "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </div>

        <div className="dialog-foot task-foot">
          <span className="task-foot-meta">
            {loading ? "读取中…" : error ? "读取失败" : `共 ${rows?.length ?? 0} 个进程`}
          </span>
          <div className="task-foot-end">
            <Pager
              total={rows?.length ?? 0}
              limit={pager.limit}
              offset={pager.offset}
              disabled={loading}
              onOffsetChange={pager.setOffset}
              onLimitChange={pager.setLimit}
            />
            <button type="button" className="btn btn-soft" onClick={onClose}>
              关闭
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}