// 长期记忆页面：搜索、作用域筛选、软删、手工补录、含已删除查看。
//
// 数据只走 lib/memoryApi.ts 的四个 Tauri 命令，页面里没有 fetch / XHR / WebSocket。
// 列表接口按作用域逐条取，没有跨作用域聚合命令：
//   - 选「全部」时固定查全局 + 交战两份；填了目标 ID 再并入主机 + 本次会话。
//   - 「含已删除」对当前活条目的标题逐个查 history，再按 id 去重合并；
//     纯墓碑标题（当前没有任何活条目）发现不了，这是接口边界。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "../../../components/ui/button";
import { Checkbox } from "../../../components/ui/checkbox";
import { Input } from "../../../components/ui/input";
import { Textarea } from "../../../components/ui/textarea";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../../components/ui/select";
import { IconInbox, IconSearch, IconTrash, IconWarning } from "../../../components/icons";
import { useToast } from "../../../components/ui/toast";
import {
  MAX_MEMORY_LIST_LIMIT,
  deleteMemory,
  historyMemories,
  listMemories,
  writeMemory,
  type MemoryEntry,
  type MemoryKind,
  type MemoryScope,
} from "../../../lib/memoryApi";
import "./memory.css";

/** 搜索输入防抖时长（毫秒）；停止输入后才更新过滤词。 */
const FILTER_DEBOUNCE_MS = 320;

/** 历史查询的并发批大小；标题多时避免一次打满 invoke 队列。 */
const HISTORY_BATCH_SIZE = 6;

/** 作用域筛选值；`all` 表示聚合查看。 */
type ScopeFilter = "all" | MemoryScope;

/** 一次列表查询的目标（作用域 + 作用域键）。 */
interface MemoryTarget {
  scope: MemoryScope;
  scopeKey: string;
}

/** 作用域筛选项；顺序即界面顺序。 */
const SCOPE_FILTERS: { value: ScopeFilter; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "agent", label: "主机" },
  { value: "global", label: "全局" },
  { value: "run", label: "本次会话" },
  { value: "engagement", label: "本次交战" },
];

/** 作用域中文名。 */
const SCOPE_LABELS: Record<MemoryScope, string> = {
  run: "本次会话",
  agent: "主机",
  engagement: "本次交战",
  global: "全局",
};

/** 类型中文名。 */
const KIND_LABELS: Record<MemoryKind, string> = {
  fact: "事实",
  preference: "偏好",
  procedure: "流程",
  outcome: "结论",
  lesson: "教训",
};

/** 手工补录可选的类型；与 KIND_LABELS 顺序一致。 */
const KIND_OPTIONS: MemoryKind[] = ["fact", "preference", "procedure", "outcome", "lesson"];

/** 写入来源中文名；未知值原样显示。 */
const SOURCE_LABELS: Record<string, string> = {
  tool: "工具",
  user: "人工",
  skill: "技能",
  distill: "蒸馏",
};

/** 全局与交战作用域的固定键，与 Rust 侧一致。 */
const FIXED_SCOPE_KEY = "default";

/** 把异常还原成可读中文。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** Unix 毫秒 → 本地时间；0 或非法值给占位符。 */
function formatTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "未知时间";
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "未知时间";
  return date.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/** 未知类型按事实显示；CSS 仍按原始值匹配颜色。 */
function kindLabel(kind: string): string {
  return KIND_LABELS[kind.trim().toLowerCase() as MemoryKind] ?? KIND_LABELS.fact;
}

/** 作用域名称；未知值原样显示。 */
function scopeLabel(scope: string): string {
  return SCOPE_LABELS[scope.trim().toLowerCase() as MemoryScope] ?? scope;
}

/** 按主键去重，保留更新时间较新的那条。 */
function dedupe(entries: MemoryEntry[]): MemoryEntry[] {
  const byId = new Map<number, MemoryEntry>();
  for (const entry of entries) {
    const previous = byId.get(entry.id);
    if (previous === undefined || previous.updated_at < entry.updated_at) {
      byId.set(entry.id, entry);
    }
  }
  return [...byId.values()].sort((left, right) => right.updated_at - left.updated_at);
}

/** 根据筛选条件算出要查的作用域列表。 */
function buildTargets(filter: ScopeFilter, key: string): MemoryTarget[] {
  const trimmed = key.trim();
  if (filter === "all") {
    const targets: MemoryTarget[] = [
      { scope: "global", scopeKey: FIXED_SCOPE_KEY },
      { scope: "engagement", scopeKey: FIXED_SCOPE_KEY },
    ];
    if (trimmed !== "") {
      targets.push({ scope: "agent", scopeKey: trimmed });
      targets.push({ scope: "run", scopeKey: trimmed });
    }
    return targets;
  }
  if (filter === "global" || filter === "engagement") {
    return [{ scope: filter, scopeKey: FIXED_SCOPE_KEY }];
  }
  return trimmed === "" ? [] : [{ scope: filter, scopeKey: trimmed }];
}

/** 某个作用域键是否必须由用户填写。 */
function needsScopeKey(filter: ScopeFilter): boolean {
  return filter === "agent" || filter === "run";
}

/** 长期记忆页面。 */
export default function MemoryPage() {
  const toast = useToast();

  // 搜索框草稿与生效过滤词分开：防抖结束后才更新列表过滤。
  const [draftQuery, setDraftQuery] = useState("");
  const [query, setQuery] = useState("");

  // 作用域筛选与目标 ID；全局 / 交战不需要目标 ID。
  const [scope, setScope] = useState<ScopeFilter>("all");
  const [scopeKey, setScopeKey] = useState("");

  // 是否把已删除的历史版本并进来。
  const [includeDeleted, setIncludeDeleted] = useState(false);

  // 列表数据与加载状态。
  const [entries, setEntries] = useState<MemoryEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 正在删除的条目 ID；删除期间禁用该行按钮。
  const [deletingId, setDeletingId] = useState<number | null>(null);

  // 手工补录表单。
  const [showForm, setShowForm] = useState(false);
  const [formTitle, setFormTitle] = useState("");
  const [formContent, setFormContent] = useState("");
  const [formKind, setFormKind] = useState<MemoryKind>("fact");
  const [formProvenance, setFormProvenance] = useState("");
  const [saving, setSaving] = useState(false);

  // 是否成功加载过一次：决定显示整页加载还是「刷新中」。
  const loadedRef = useRef(false);
  // 请求序号：迟到的旧回包不能覆盖新结果。
  const requestSeq = useRef(0);
  // 「全部」缺目标 ID 的提示只弹一次，避免每次刷新都弹。
  const warnedRef = useRef("");

  /** 读取当前筛选下的列表；withDeleted 时再补历史版本。 */
  const load = useCallback(
    async (filter: ScopeFilter, key: string, withDeleted: boolean) => {
      const seq = ++requestSeq.current;
      const targets = buildTargets(filter, key);
      if (targets.length === 0) {
        setEntries([]);
        setError(null);
        setLoading(false);
        setRefreshing(false);
        loadedRef.current = true;
        return;
      }

      if (loadedRef.current) {
        setRefreshing(true);
      } else {
        setLoading(true);
      }
      setError(null);

      try {
        const pages = await Promise.all(
          targets.map((target) =>
            listMemories(target.scope, target.scopeKey, MAX_MEMORY_LIST_LIMIT),
          ),
        );
        let merged = dedupe(pages.flat());

        if (withDeleted) {
          // 同作用域同标题只查一次；返回里包含被取代的旧值和墓碑。
          const uniqueTitles = new Map<string, MemoryEntry>();
          for (const entry of merged) {
            uniqueTitles.set(`${entry.scope}\u0000${entry.scope_key}\u0000${entry.title}`, entry);
          }
          const titleList = [...uniqueTitles.values()];
          const historyPages: MemoryEntry[] = [];
          for (let index = 0; index < titleList.length; index += HISTORY_BATCH_SIZE) {
            const batch = titleList.slice(index, index + HISTORY_BATCH_SIZE);
            const results = await Promise.all(
              batch.map((entry) =>
                historyMemories(
                  entry.scope as MemoryScope,
                  entry.scope_key,
                  entry.title,
                  MAX_MEMORY_LIST_LIMIT,
                ).catch(() => [] as MemoryEntry[]),
              ),
            );
            for (const page of results) {
              historyPages.push(...page);
            }
          }
          merged = dedupe([...merged, ...historyPages]);
        }

        if (requestSeq.current !== seq) return;
        setEntries(merged);
        loadedRef.current = true;
      } catch (caught) {
        if (requestSeq.current !== seq) return;
        setError(errorText(caught));
      } finally {
        if (requestSeq.current !== seq) return;
        setLoading(false);
        setRefreshing(false);
      }
    },
    [],
  );

  // 输入防抖：停止输入 320ms 后才更新过滤词。
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(draftQuery.trim()), FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [draftQuery]);

  // 作用域、目标 ID、含已删除变化时重新取数。
  useEffect(() => {
    void load(scope, scopeKey, includeDeleted);
  }, [scope, scopeKey, includeDeleted, load]);

  // 「全部」未填目标 ID 时只聚合全局与交战，给一次黄色提示。
  useEffect(() => {
    if (scope !== "all" || scopeKey.trim() !== "") {
      warnedRef.current = "";
      return;
    }
    if (warnedRef.current === "all-empty") return;
    warnedRef.current = "all-empty";
    toast("未填写目标 ID：只聚合全局与交战记忆", "warn");
  }, [scope, scopeKey, toast]);

  // 搜索在本地过滤（列表接口没有关键词参数），覆盖标题、正文、类型与作用域键。
  const visible = useMemo(() => {
    if (query === "") return entries;
    const needle = query.toLowerCase();
    return entries.filter((entry) =>
      [entry.title, entry.content, entry.kind, entry.scope_key, entry.source]
        .join("\u0000")
        .toLowerCase()
        .includes(needle),
    );
  }, [entries, query]);

  /** 当前筛选是否可用于手工写入；「全部」没有唯一作用域，不能写。 */
  const writeScope: MemoryScope | null = scope === "all" ? null : scope;
  /** 实际写库使用的作用域键：全局 / 交战固定 default。 */
  const writeKey =
    writeScope === null || writeScope === "global" || writeScope === "engagement"
      ? FIXED_SCOPE_KEY
      : scopeKey.trim();
  /** 当前筛选缺目标 ID 时不请求，直接给空态。 */
  const missingTarget = needsScopeKey(scope) && scopeKey.trim() === "";

  /** 删除一条记忆；软删无需二次确认，成功后就地刷新。 */
  const handleDelete = async (entry: MemoryEntry) => {
    if (deletingId !== null) return;
    setDeletingId(entry.id);
    try {
      const removed = await deleteMemory({
        scope: entry.scope as MemoryScope,
        scopeKey: entry.scope_key,
        id: entry.id,
        operator: "local",
      });
      if (!removed) {
        toast("该记忆已不存在，正在刷新列表", "warn");
      } else {
        toast("已删除记忆（30 天内可在「含已删除」里查看）", "info");
      }
      await load(scope, scopeKey, includeDeleted);
    } catch (caught) {
      toast(errorText(caught), "error");
    } finally {
      setDeletingId(null);
    }
  };

  /** 手工补录：只写 user / trusted，操作员固定 local。 */
  const handleCreate = async () => {
    if (writeScope === null) {
      toast("先在「全部」以外的页签选择具体作用域", "warn");
      return;
    }
    const title = formTitle.trim();
    const content = formContent.trim();
    if (title === "" || content === "") {
      toast("标题与正文都不能为空", "warn");
      return;
    }
    if (writeKey === "") {
      toast("请先填写目标 ID", "warn");
      return;
    }

    setSaving(true);
    try {
      await writeMemory({
        scope: writeScope,
        scopeKey: writeKey,
        agentId: writeScope === "agent" ? writeKey : "",
        entry: {
          title,
          content,
          kind: formKind,
          confidence: null,
          provenance: formProvenance.trim(),
          source_run_id: "",
        },
        source: "user",
        trust: "trusted",
        operator: "local",
      });
      toast("已写入记忆", "info");
      setFormTitle("");
      setFormContent("");
      setFormProvenance("");
      await load(scope, scopeKey, includeDeleted);
    } catch (caught) {
      toast(errorText(caught), "error");
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="panel knowledge-page" aria-label="长期记忆">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconInbox className="i-14" /> 长期记忆
          </span>
          <span className="knowledge-subtitle">
            按作用域隔离的事实、偏好、流程与教训；工具写入默认不可信
          </span>
        </div>
        <div className="panel-actions">
          <label className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              value={draftQuery}
              placeholder="搜索标题、正文或类型"
              aria-label="搜索长期记忆"
              onChange={(event) => setDraftQuery(event.target.value)}
            />
          </label>
        </div>
      </div>

      <div className="knowledge-toolbar memory-toolbar">
        <div className="memory-toolbar-main">
          <div className="knowledge-filters" role="group" aria-label="按作用域筛选">
            {SCOPE_FILTERS.map((filter) => {
              const active = scope === filter.value;
              return (
                <Button
                  key={filter.value}
                  type="button"
                  size="sm"
                  variant="ghost"
                  className={active ? "memory-filter is-active" : "memory-filter"}
                  aria-pressed={active}
                  onClick={() => setScope(filter.value)}
                >
                  {filter.label}
                </Button>
              );
            })}
          </div>

          {needsScopeKey(scope) ? (
            <Input
              className="memory-scope-key"
              value={scopeKey}
              placeholder={scope === "agent" ? "目标 ID（agent_id）" : "会话 ID（run_id）"}
              aria-label="作用域目标 ID"
              onChange={(event) => setScopeKey(event.target.value)}
            />
          ) : null}

          <label className="settings-check-line memory-deleted-toggle">
            <Checkbox
              checked={includeDeleted}
              onCheckedChange={(value) => setIncludeDeleted(value === true)}
            />
            <span>含已删除</span>
          </label>
        </div>

        <div className="memory-toolbar-actions">
          <span className="knowledge-count">
            {refreshing ? "刷新中…" : `共 ${entries.length} 条 · 显示 ${visible.length} 条`}
          </span>
          <Button
            type="button"
            size="sm"
            variant="soft"
            disabled={refreshing}
            onClick={() => void load(scope, scopeKey, includeDeleted)}
          >
            {refreshing ? "刷新中…" : "刷新"}
          </Button>
          <Button
            type="button"
            size="sm"
            variant={showForm ? "ghost" : "default"}
            disabled={writeScope === null}
            title={writeScope === null ? "先选一个具体作用域才能补录" : undefined}
            onClick={() => setShowForm((previous) => !previous)}
          >
            {showForm ? "收起补录" : "手工补录"}
          </Button>
        </div>
      </div>

      {showForm && writeScope !== null ? (
        <div className="memory-form">
          <div className="memory-form-grid">
            <Input
              value={formTitle}
              placeholder="标题；同作用域同标题会覆盖旧值"
              aria-label="记忆标题"
              onChange={(event) => setFormTitle(event.target.value)}
            />
            <Select value={formKind} onValueChange={(value) => setFormKind(value as MemoryKind)}>
              <SelectTrigger className="memory-kind-select" aria-label="记忆类型">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {KIND_OPTIONS.map((kind) => (
                  <SelectItem key={kind} value={kind}>
                    {KIND_LABELS[kind]}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <Textarea
            className="memory-form-content"
            value={formContent}
            placeholder="正文；写清楚结论与适用条件"
            aria-label="记忆正文"
            onChange={(event) => setFormContent(event.target.value)}
          />
          <div className="memory-form-grid">
            <Input
              value={formProvenance}
              placeholder="证据来源（可空）"
              aria-label="证据来源"
              onChange={(event) => setFormProvenance(event.target.value)}
            />
            <div className="memory-form-foot">
              <span className="form-hint">
                {`写入 ${scopeLabel(writeScope)} · ${writeKey} · 人工 / 可信`}
              </span>
              <Button
                type="button"
                size="sm"
                disabled={saving}
                onClick={() => void handleCreate()}
              >
                {saving ? "写入中…" : "写入记忆"}
              </Button>
            </div>
          </div>
        </div>
      ) : null}

      {error !== null && entries.length > 0 ? (
        <div className="knowledge-error" role="alert">
          <IconWarning className="i-14" />
          <span>读取失败：{error}（当前显示上一次成功结果）</span>
        </div>
      ) : null}

      <div className="knowledge-scroll">
        {loading && entries.length === 0 ? (
          <div className="knowledge-empty">
            <p>正在读取长期记忆…</p>
          </div>
        ) : error !== null && entries.length === 0 ? (
          <div className="knowledge-empty is-error">
            <span className="empty-icon">
              <IconWarning className="i-22" />
            </span>
            <h3>长期记忆读取失败</h3>
            <p>{error}</p>
            <Button variant="soft" type="button" onClick={() => void load(scope, scopeKey, includeDeleted)}>
              重试
            </Button>
          </div>
        ) : missingTarget ? (
          <div className="knowledge-empty">
            <span className="empty-icon">
              <IconInbox className="i-22" />
            </span>
            <h3>先填写目标 ID</h3>
            <p>
              {scope === "agent"
                ? "主机作用域按 agent_id 隔离，填写后才会读取该主机的记忆。"
                : "本次会话作用域按 run_id 隔离，填写后才会读取该会话的记忆。"}
            </p>
          </div>
        ) : visible.length === 0 ? (
          <div className="knowledge-empty">
            <span className="empty-icon">
              <IconInbox className="i-22" />
            </span>
            <h3>{entries.length === 0 ? "这个作用域还没有记忆" : "没有匹配的记忆"}</h3>
            <p>
              {entries.length === 0
                ? "AI 在工具调用与回合结束时会沉淀记忆；也可以点「手工补录」写入人工确认的事实。"
                : "换个关键词，或切换上方的作用域筛选。"}
            </p>
          </div>
        ) : (
          visible.map((entry) => {
            const deleted = entry.deleted_at > 0;
            const superseded = entry.superseded_by !== null;
            const archived = entry.archived_at > 0;
            return (
              <article className="knowledge-card memory-card" key={entry.id}>
                <div className="knowledge-card-head">
                  <span className="knowledge-kind" data-kind={entry.kind.trim().toLowerCase()}>
                    {kindLabel(entry.kind)}
                  </span>
                  {deleted ? <span className="memory-flag is-deleted">已删除</span> : null}
                  {superseded ? <span className="memory-flag is-superseded">已被取代</span> : null}
                  {archived ? <span className="memory-flag is-archived">已归档</span> : null}
                  <h3 className="knowledge-title">{entry.title}</h3>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    className="knowledge-delete"
                    title={deleted ? "该条目已删除" : "软删除这条记忆"}
                    aria-label={`删除记忆 ${entry.title}`}
                    disabled={deleted || deletingId === entry.id}
                    onClick={() => void handleDelete(entry)}
                  >
                    <IconTrash className="i-14" />
                  </Button>
                </div>

                <p className="knowledge-content">{entry.content}</p>

                <div className="knowledge-meta">
                  <span>
                    {scopeLabel(entry.scope)}
                    {entry.scope_key !== FIXED_SCOPE_KEY || entry.scope === "agent" || entry.scope === "run"
                      ? ` · ${entry.scope_key}`
                      : ""}
                  </span>
                  <span>来源 {SOURCE_LABELS[entry.source] ?? entry.source}</span>
                  <span>{entry.trust === "trusted" ? "可信" : "不可信"}</span>
                  <span>更新 {formatTime(entry.updated_at)}</span>
                  <span title="被注入 AI 上下文的次数">引用 {entry.last_hit_at > 0 ? formatTime(entry.last_hit_at) : "从未"}</span>
                  <span>置信度 {entry.confidence.toFixed(2)}</span>
                  {entry.deleted_at > 0 ? <span>删除于 {formatTime(entry.deleted_at)}</span> : null}
                  {entry.provenance !== "" ? <span>证据 {entry.provenance}</span> : null}
                  {entry.agent_id !== "" ? <span>主机 {entry.agent_id}</span> : null}
                </div>
              </article>
            );
          })
        )}
      </div>
    </section>
  );
}