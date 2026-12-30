// 进程面板：真实下发 `ps` 命令并解析 agent 回包，支持关键词过滤（名称/PID/用户）与列排序。
import { useEffect, useMemo, useState } from "react";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { Input } from "../../components/ui/input";
import { PanelActions, PanelHeader, PanelSearch, PanelTitle, PanelTitleGroup } from "../../components/ui/panel-header";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "../../components/ui/table";
import {
  describeAgentTaskError,
  runProcessList,
  TASK_TIMEOUT_MS,
  type ProcessRow,
} from "../../lib/sessionActions";
import { cn } from "../../lib/utils";
import { IconInbox, IconList, IconSearch, IconSortArrow, IconWarning } from "../../components/icons";
import { Pager } from "../../components/Pager";
import { useClientPager } from "../../lib/useClientPager";

/** 超时秒数：只用于界面文案，避免在 JSX 里写魔数。 */
const TASK_TIMEOUT_SECONDS = TASK_TIMEOUT_MS / 1000;

/** 尚未拿到进程数据时复用同一个空数组。 */
const EMPTY_PROCESS_ROWS: ProcessRow[] = [];

type ProcessSortKey = "name" | "pid" | "ppid" | "threads";

/** 进程面板入参。 */
export interface ProcessPanelProps {
  /** 目标 agent 的 8 位短 id */
  agentId: string;
  /** 主机名，用于标题副文案 */
  host: string;
  /** 工作台内是否当前可见（W17） */
  active?: boolean;
}

/** 进程面板。挂载即下发任务，卸载后不再写状态。 */
export function ProcessPanel({ agentId, host, active = true }: ProcessPanelProps) {
  const [rows, setRows] = useState<ProcessRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [reloadToken, setReloadToken] = useState(0);
  const [query, setQuery] = useState("");
  const [sortKey, setSortKey] = useState<ProcessSortKey>("pid");
  const [sortDir, setSortDir] = useState<1 | -1>(1);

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

  const filtered = useMemo(() => {
    const source = rows ?? EMPTY_PROCESS_ROWS;
    const needle = query.trim().toLowerCase();
    const list = needle
      ? source.filter(
          (row) =>
            row.name.toLowerCase().includes(needle) ||
            String(row.pid).includes(needle) ||
            (row.user ?? "").toLowerCase().includes(needle),
        )
      : source.slice();
    list.sort((a, b) => {
      if (sortKey === "name") return a.name.localeCompare(b.name) * sortDir;
      return ((Number(a[sortKey]) || 0) - (Number(b[sortKey]) || 0)) * sortDir;
    });
    return list;
  }, [rows, query, sortKey, sortDir]);

  const pager = useClientPager(filtered);
  const resetPage = pager.reset;

  useEffect(() => {
    resetPage();
  }, [query, sortKey, sortDir, resetPage]);

  const toggleSort = (key: ProcessSortKey) => {
    if (sortKey === key) {
      setSortDir((prev) => (prev === 1 ? -1 : 1));
    } else {
      setSortKey(key);
      setSortDir(key === "threads" ? -1 : 1);
    }
  };

  const reload = () => setReloadToken((value) => value + 1);

  const renderSortHead = (key: ProcessSortKey, label: string, className: string, right = false) => (
    <TableHead
      className={cn(className, right && "text-right")}
      aria-sort={sortKey === key ? (sortDir === 1 ? "ascending" : "descending") : "none"}
    >
      <button
        type="button"
        className={cn("th-sort", sortKey === key && "is-sorted", right && "justify-end")}
        onClick={() => toggleSort(key)}
      >
        {label}
        <IconSortArrow className="i-12 sort-ico" />
      </button>
    </TableHead>
  );

  return (
    <section className="process-panel is-embedded" aria-busy={loading} data-active={active ? "1" : "0"}>
      <PanelHeader className="gap-2">
        <PanelTitleGroup className="gap-2">
          <PanelTitle>
            <IconList className="i-14" /> 进程管理
          </PanelTitle>
          <span className="process-target" title={`${agentId} · ${host}`}>
            <span className="mono">{agentId}</span> · {host}
          </span>
        </PanelTitleGroup>
        <PanelActions className="gap-2">
          <PanelSearch className="w-[200px] min-w-[120px] max-[760px]:w-[140px]">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="筛选进程名 / PID / 用户"
              aria-label="筛选进程"
              autoComplete="off"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </PanelSearch>
          <Button variant="soft" size="sm" type="button" disabled={loading} onClick={reload}>
            刷新
          </Button>
        </PanelActions>
      </PanelHeader>

      <div className="process-body">
        {loading ? (
          <EmptyState
            icon={<span className="task-spinner" aria-hidden="true" />}
            title="正在读取进程列表…"
            description={`已下发 ps 命令，等待 agent 回应，最长 ${TASK_TIMEOUT_SECONDS} 秒。`}
          />
        ) : error ? (
          <EmptyState
            isError
            icon={<IconWarning className="i-20" />}
            title="进程列表读取失败"
            description={error}
            actions={
              <Button variant="soft" size="sm" type="button" onClick={reload}>
                重新读取
              </Button>
            }
          />
        ) : rows && rows.length === 0 ? (
          <EmptyState
            icon={<IconInbox className="i-20" />}
            title="没有返回进程数据"
            description="agent 已回包，但输出里没有可解析的进程行。请确认目标平台支持 ps 命令。"
          />
        ) : filtered.length === 0 ? (
          <EmptyState
            icon={<IconInbox className="i-20" />}
            title="没有匹配的进程"
            description="清空搜索关键词以查看全部进程。"
            actions={
              <Button variant="soft" size="sm" type="button" onClick={() => setQuery("")}>
                清空筛选
              </Button>
            }
          />
        ) : (
          <div className="task-table-wrap">
            <Table className="task-table process-table">
              <TableHeader>
                <TableRow>
                  {renderSortHead("name", "名称", "col-name")}
                  {renderSortHead("pid", "PID", "col-pid", true)}
                  {renderSortHead("ppid", "PPID", "col-ppid", true)}
                  <TableHead className="col-session text-right">会话</TableHead>
                  <TableHead className="col-arch">架构</TableHead>
                  {renderSortHead("threads", "线程", "col-threads", true)}
                  <TableHead className="col-user">用户</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {pager.slice.map((row) => (
                  <TableRow key={`${row.pid}-${row.name}`}>
                    <TableCell className="col-name mono font-medium text-text" title={row.name}>
                      {row.name}
                    </TableCell>
                    <TableCell className="col-pid mono text-right tabular-nums">{row.pid}</TableCell>
                    <TableCell className="col-ppid mono text-right tabular-nums text-text-3">{row.ppid}</TableCell>
                    <TableCell className="col-session mono text-right tabular-nums text-text-3">{row.session}</TableCell>
                    <TableCell className="col-arch text-text-2">{row.arch || "—"}</TableCell>
                    <TableCell className="col-threads mono text-right tabular-nums">{row.threads}</TableCell>
                    <TableCell className="col-user text-text-2" title={row.user || undefined}>
                      {row.user || "—"}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
        )}
      </div>

      <div className="process-foot">
        <span className="process-count">
          {loading
            ? "读取中…"
            : error
              ? "读取失败"
              : query.trim()
                ? `命中 ${filtered.length} / 共 ${rows?.length ?? 0} 个进程`
                : `共 ${rows?.length ?? 0} 个进程`}
        </span>
        <Pager
          total={filtered.length}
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
