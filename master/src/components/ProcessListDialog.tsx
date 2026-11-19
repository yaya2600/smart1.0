// 进程列表弹窗：真实下发 `ps` 命令并解析 agent 回包。
//
// 数据来源是本机 Core 的任务下发与输出读取，
// 不读取任何前端演示数据。等待期间显示明确的加载态；超过 20 秒没有回包时
// 提示「agent 未响应」，让操作员区分「没有进程」和「命令没送达」。
import { useEffect, useState } from "react";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import {
  describeAgentTaskError,
  runProcessList,
  TASK_TIMEOUT_MS,
  type ProcessRow,
} from "../lib/sessionActions";
import { IconInbox, IconList, IconWarning } from "./icons";
import { Pager } from "./Pager";
import { useClientPager } from "../lib/useClientPager";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./ui/table";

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

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent className="max-w-[720px]" aria-busy={loading}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
              aria-hidden="true"
            >
              <IconList className="i-16" />
            </span>
            <div>
              <DialogTitle>进程列表</DialogTitle>
              <DialogDescription>
                <span className="mono">{agentId}</span> · {host} · 实时读取 agent 进程表
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className="flex min-h-[240px] flex-col gap-3">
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
              <Button variant="soft" type="button" onClick={() => setReloadToken((value) => value + 1)}>
                重新读取
              </Button>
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
              <Table className="task-table process-table">
                <TableHeader>
                  <TableRow>
                    <TableHead className="col-name">名称</TableHead>
                    <TableHead className="col-pid">PID</TableHead>
                    <TableHead className="col-ppid">PPID</TableHead>
                    <TableHead className="col-session">会话</TableHead>
                    <TableHead className="col-arch">架构</TableHead>
                    <TableHead className="col-threads">线程</TableHead>
                    <TableHead className="col-user">用户</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {pager.slice.map((row) => (
                    <TableRow key={`${row.pid}-${row.name}`}>
                      <TableCell className="col-name mono" title={row.name}>
                        {row.name}
                      </TableCell>
                      <TableCell className="col-pid mono">{row.pid}</TableCell>
                      <TableCell className="col-ppid mono">{row.ppid}</TableCell>
                      <TableCell className="col-session mono">{row.session}</TableCell>
                      <TableCell className="col-arch">{row.arch || "—"}</TableCell>
                      <TableCell className="col-threads mono">{row.threads}</TableCell>
                      <TableCell className="col-user" title={row.user || undefined}>
                        {row.user || "—"}
                      </TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
          )}
        </div>

        <DialogFooter>
          <span className="min-w-0 break-words text-[10.5px] text-text-3">
            {loading ? "读取中…" : error ? "读取失败" : `共 ${rows?.length ?? 0} 个进程`}
          </span>
          <div className="ml-auto flex items-center gap-2.5">
            <Pager
              total={rows?.length ?? 0}
              limit={pager.limit}
              offset={pager.offset}
              disabled={loading}
              onOffsetChange={pager.setOffset}
              onLimitChange={pager.setLimit}
            />
            <Button variant="soft" type="button" onClick={onClose}>
              关闭
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
