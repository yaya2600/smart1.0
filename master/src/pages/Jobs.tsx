// 作业中心页：列出全部 agent 的待执行队列，支持筛选与分页。
//
// 数据只走 Tauri 命令 `job_list`（lib/jobsApi.ts 负责参数折叠与回执容错），
// 页面里没有 fetch / XHR / WebSocket。服务端负责十六进制归一、子串过滤与
// 分页 clamp，前端只维护「草稿输入 → 已应用条件」这一层状态：
// - 输入框改的是草稿，点「查询」才落到 filters 并回到第一页；
// - 「刷新」沿用已应用条件重发，不读取编辑中的草稿；
// - 分页与筛选共用同一份 effect，任何变化都从服务端重新取一页。
import { useEffect, useState, type FormEvent } from "react";
import { Input } from "../components/ui/input";
import { Button } from "../components/ui/button";
import { IconInbox, IconSearch, IconSliders } from "../components/icons";
import { Pager } from "../components/Pager";
import { useToast } from "../components/ui/toast";
import { DEFAULT_JOB_PAGE_SIZE, jobList, type JobPage, type JobQuery, type JobSummary } from "../lib/jobsApi";
import { formatBytes } from "../lib/payloadFormat";
import { formatDateTime } from "../lib/timeFormat";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "../components/ui/table";

/** 空值占位符：表格里不出现空白单元格。 */
const EMPTY_TEXT = "—";

/** 筛选草稿：四个文本输入框的原样内容，点「查询」后才生效。 */
interface FilterDraft {
  /** Agent 编号，接受 `2A` / `0x2A` / 八位大写写法 */
  agentId: string;
  /** request 编号，十六进制 */
  requestId: string;
  /** 命令行关键字，服务端做子串匹配 */
  command: string;
  /** 任务号关键字，服务端做子串匹配 */
  taskId: string;
}

/** 初始草稿：全部为空表示不过滤。 */
const EMPTY_DRAFT: FilterDraft = { agentId: "", requestId: "", command: "", taskId: "" };

/** 空页：首屏渲染前的占位，避免表格读到 undefined。 */
const EMPTY_PAGE: JobPage = {
  total: 0,
  limit: DEFAULT_JOB_PAGE_SIZE,
  offset: 0,
  items: [],
};

/** 错误对象 → 可读文案；非 Error 的抛出值统一字符串化。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** 草稿 → 查询条件；空白输入不下发，避免空串被当成有效过滤。 */
function draftToQuery(draft: FilterDraft): JobQuery {
  const query: JobQuery = {};
  const agentId = draft.agentId.trim();
  const requestId = draft.requestId.trim();
  const command = draft.command.trim();
  const taskId = draft.taskId.trim();
  if (agentId !== "") query.agentId = agentId;
  if (requestId !== "") query.requestId = requestId;
  if (command !== "") query.command = command;
  if (taskId !== "") query.taskId = taskId;
  return query;
}

/** 单行渲染：命令号十进制为主、十六进制放悬停提示，便于对协议文档。 */
function JobRow({ item }: { item: JobSummary }) {
  const commandHex = `0x${item.commandId.toString(16).toUpperCase()}`;
  return (
    <TableRow className="jobs-row">
      <TableCell className="mono jobs-hex col-agent" title={item.agentId}>
        {item.agentId}
      </TableCell>
      <TableCell className="mono col-command" title={`命令号 ${item.commandId}（${commandHex}）`}>
        {item.commandId}
      </TableCell>
      <TableCell className="mono jobs-hex col-request" title={item.requestId}>
        {item.requestId}
      </TableCell>
      <TableCell className="col-task" title={item.taskId}>
        {item.taskId || EMPTY_TEXT}
      </TableCell>
      <TableCell className="col-line" title={item.commandLine}>
        {item.commandLine || EMPTY_TEXT}
      </TableCell>
      <TableCell className="col-operator" title={item.operator ?? EMPTY_TEXT}>
        {item.operator ?? EMPTY_TEXT}
      </TableCell>
      <TableCell className="mono col-size">{formatBytes(item.payloadSize)}</TableCell>
      <TableCell className="mono col-time">{formatDateTime(item.createdAt)}</TableCell>
    </TableRow>
  );
}

export function Jobs() {
  // 已应用的筛选条件：只有点「查询」时才更新
  const [filters, setFilters] = useState<JobQuery>({});
  // 草稿输入：随敲键变化，不直接触发请求
  const [draft, setDraft] = useState<FilterDraft>(EMPTY_DRAFT);
  // 每页条数：默认与 core 的 50 对齐
  const [limit, setLimit] = useState(DEFAULT_JOB_PAGE_SIZE);
  // 当前跳过条数
  const [offset, setOffset] = useState(0);
  // 手动刷新计数：条件不变时也能强制重发
  const [reload, setReload] = useState(0);
  // 请求进行中：禁用查询与翻页，避免连点并发
  const [loading, setLoading] = useState(false);
  // 读取失败文案；null 表示最近一次请求成功
  const [error, setError] = useState<string | null>(null);
  // 当前页数据
  const [page, setPage] = useState<JobPage>(EMPTY_PAGE);
  // 全局 Toast：成功绿 / 警告黄 / 失败红
  const toast = useToast();

  // 取数：条件、分页或刷新计数任一变化都重新请求；卸载后丢弃迟到回执
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    jobList({ ...filters, limit, offset })
      .then((next) => {
        if (cancelled) return;
        setPage(next);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setError(errorText(cause));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [filters, limit, offset, reload]);

  /** 提交筛选：落条件、回第一页；重复提交同样值靠 reload 强制重发。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setFilters(draftToQuery(draft));
    setOffset(0);
    setReload((value) => value + 1);
  };

  /** 清空筛选：草稿与已应用条件一起归零。 */
  const handleReset = () => {
    setDraft(EMPTY_DRAFT);
    setFilters({});
    setOffset(0);
    setReload((value) => value + 1);
  };

  /** 手动刷新：沿用已应用条件，给一次即时反馈。 */
  const handleRefresh = () => {
    setReload((value) => value + 1);
    toast("正在刷新作业队列", "success");
  };

  /** 改每页条数：回到第一页，避免旧 offset 越界。 */
  const handleLimitChange = (next: number) => {
    setLimit(next);
    setOffset(0);
  };

  // 失败提示已经在表格外单独展示，这里只补一次 Toast，避免用户漏看
  useEffect(() => {
    if (error !== null) toast(`作业队列读取失败：${error}`, "error");
  }, [error, toast]);

  const isEmpty = page.items.length === 0;

  return (
    <section className="panel jobs-panel" aria-label="作业中心">
      {/* 面板头：标题 + 四个筛选框 + 查询 / 清空 / 刷新 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconSliders className="i-16" /> 作业中心
          </span>
        </div>
        <form className="panel-actions" onSubmit={handleSubmit}>
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="Agent ID"
              aria-label="按 Agent ID 过滤"
              autoComplete="off"
              value={draft.agentId}
              onChange={(event) => setDraft({ ...draft, agentId: event.target.value })}
            />
          </div>
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="request id"
              aria-label="按 request id 过滤"
              autoComplete="off"
              value={draft.requestId}
              onChange={(event) => setDraft({ ...draft, requestId: event.target.value })}
            />
          </div>
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="任务号"
              aria-label="按任务号过滤"
              autoComplete="off"
              value={draft.taskId}
              onChange={(event) => setDraft({ ...draft, taskId: event.target.value })}
            />
          </div>
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="命令行关键字"
              aria-label="按命令行关键字过滤"
              autoComplete="off"
              value={draft.command}
              onChange={(event) => setDraft({ ...draft, command: event.target.value })}
            />
          </div>
          <Button variant="soft" type="submit" disabled={loading}>
            {loading ? "加载中…" : "查询"}
          </Button>
          <Button variant="ghost" type="button" onClick={handleReset} disabled={loading}>
            清空
          </Button>
          <Button variant="soft" type="button" onClick={handleRefresh} disabled={loading}>
            刷新
          </Button>
        </form>
      </div>

      {/* 读取失败：错误条常驻到下一次成功为止 */}
      {error !== null ? (
        <div className="events-alert" role="alert">
          <span>作业队列读取失败：{error}</span>
        </div>
      ) : null}

      {/* 表格与空态同容器：.table-wrap.is-empty 的既有规则依赖这一点 */}
      <div className={isEmpty ? "table-wrap jobs-wrap is-empty" : "table-wrap jobs-wrap"}>
        <Table className="session-table jobs-table">
          <TableHeader>
            <TableRow>
              <TableHead className="col-agent">Agent</TableHead>
              <TableHead className="col-command">命令号</TableHead>
              <TableHead className="col-request">request</TableHead>
              <TableHead className="col-task">任务号</TableHead>
              <TableHead className="col-line">命令行</TableHead>
              <TableHead className="col-operator">操作者</TableHead>
              <TableHead className="col-size">载荷</TableHead>
              <TableHead className="col-time">入队时间</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {page.items.map((item) => (
              <JobRow key={`${item.agentId}-${item.requestId}`} item={item} />
            ))}
          </TableBody>
        </Table>

        {/* 空态：区分首屏加载与确实没有排队任务 */}
        <div className="empty jobs-empty">
          <div className="empty-icon">
            <IconInbox className="i-20" />
          </div>
          <h3>{loading ? "正在加载作业队列" : "暂无排队任务"}</h3>
          <p>
            {loading
              ? "正在向 core 读取各 agent 的待执行队列，稍候即可浏览。"
              : "所有 agent 当前都没有待执行命令；新下发的任务会按入队顺序列在这里。"}
          </p>
        </div>
      </div>

      {/* 面板脚：总数 / 本页条数 / 分页 */}
      <footer className="panel-foot">
        <span>
          共 {page.total} 条 · 本页 {page.items.length} 条
        </span>
        <div className="foot-meta">
          <Pager
            total={page.total}
            limit={limit}
            offset={offset}
            disabled={loading}
            onOffsetChange={setOffset}
            onLimitChange={handleLimitChange}
          />
        </div>
      </footer>
    </section>
  );
}
