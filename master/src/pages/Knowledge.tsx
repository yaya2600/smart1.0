// AI 知识库页面：搜索、按类型筛选、查看与删除已确认入库的知识。
//
// 数据全部来自 teamserver `/api/v1/ai/knowledge`；本页不调用模型、不生成内容。
// 入库入口在 AI 对话页的「蒸馏本会话」：蒸馏只返回候选，必须人工勾选确认。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { IconInbox, IconSearch, IconTrash, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import { parseHttpError } from "../lib/apiError";
import {
  DEFAULT_KNOWLEDGE_LIMIT,
  deleteKnowledge,
  fetchKnowledge,
  knowledgeKindLabel,
} from "../lib/knowledgeApi";
import type { KnowledgeEntry, KnowledgeKind } from "../lib/knowledgeApi";

/** 搜索输入防抖时长（毫秒）；避免每敲一个字符就请求一次。 */
const FILTER_DEBOUNCE_MS = 320;

/** 类型筛选值；空字符串表示全部类型。 */
type KindFilter = "" | KnowledgeKind;

/** 类型筛选按钮：顺序与界面一致。 */
const KIND_FILTERS: { value: KindFilter; label: string }[] = [
  { value: "", label: "全部" },
  { value: "fact", label: "事实" },
  { value: "procedure", label: "步骤" },
  { value: "lesson", label: "经验" },
  { value: "environment", label: "环境" },
];

/** 把请求异常还原成可读中文；HTTP 状态提示优先。 */
function describeError(caught: unknown): string {
  const detail = parseHttpError(caught);
  return detail.message || "请求失败，请重试";
}

/** 更新时间显示：精确到分钟，跨年补年份。 */
function formatUpdated(ms: number): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime()) || ms <= 0) return "未知时间";
  return date.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/** 来源会话只显示前 8 位；完整值放在 title 里，避免长 ID 撑破卡片。 */
function shortSession(sessionId: string): string {
  return sessionId.length > 8 ? `${sessionId.slice(0, 8)}…` : sessionId;
}

/** 把逗号分隔的标签拆成去重后的短列表；空标签直接丢弃。 */
function splitTags(tags: string): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of tags.split(",")) {
    const tag = raw.trim();
    if (!tag || seen.has(tag)) continue;
    seen.add(tag);
    result.push(tag);
    if (result.length >= 8) break;
  }
  return result;
}

/** AI 知识库页面。 */
export function Knowledge() {
  const toast = useToast();

  // 搜索框草稿与已生效关键词分开：防抖结束后才请求服务端。
  const [draftQuery, setDraftQuery] = useState("");
  const [query, setQuery] = useState("");

  // 当前类型筛选；只在前端过滤已返回的结果，不额外请求。
  const [kind, setKind] = useState<KindFilter>("");

  // 列表数据与加载状态。
  const [entries, setEntries] = useState<KnowledgeEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 正在删除的条目 ID；删除期间禁用该行按钮，避免重复提交。
  const [deletingId, setDeletingId] = useState<number | null>(null);

  // 是否成功加载过一次：决定请求期间显示整页加载还是顶部“刷新中”。
  const loadedRef = useRef(false);
  // 请求序号：慢请求晚返回时，旧结果不能覆盖新结果。
  const requestSeq = useRef(0);

  /** 读取列表；keyword 由防抖后的 query 或手动刷新传入。 */
  const load = useCallback(async (keyword: string) => {
    const seq = ++requestSeq.current;
    if (loadedRef.current) {
      setRefreshing(true);
    } else {
      setLoading(true);
    }
    setError(null);
    try {
      const items = await fetchKnowledge(keyword, DEFAULT_KNOWLEDGE_LIMIT);
      if (requestSeq.current !== seq) return;
      setEntries(items);
      loadedRef.current = true;
    } catch (caught) {
      if (requestSeq.current !== seq) return;
      setError(describeError(caught));
    } finally {
      if (requestSeq.current !== seq) return;
      setLoading(false);
      setRefreshing(false);
    }
  }, []);

  // 输入防抖：停止输入 320ms 后再请求。
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(draftQuery.trim()), FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [draftQuery]);

  // 关键词变化（含首次挂载）触发读取。
  useEffect(() => {
    void load(query);
  }, [query, load]);

  // 类型过滤在前端完成；未知类型按事实显示，但筛选时仍按原始值比较。
  const visible = useMemo(
    () =>
      kind === ""
        ? entries
        : entries.filter((entry) => entry.kind.trim().toLowerCase() === kind),
    [entries, kind],
  );

  /** 删除一条知识；必须二次确认，成功后只从本地列表移除。 */
  const handleDelete = async (entry: KnowledgeEntry) => {
    if (deletingId !== null) return;
    const confirmed = window.confirm(`删除知识「${entry.title}」？删除后无法恢复。`);
    if (!confirmed) return;

    setDeletingId(entry.id);
    try {
      const deleted = await deleteKnowledge(entry.id);
      if (!deleted) {
        toast("条目已经不存在，正在刷新列表", "warn");
        await load(query);
        return;
      }
      setEntries((previous) => previous.filter((item) => item.id !== entry.id));
      toast("已删除知识条目", "success");
    } catch (caught) {
      toast(describeError(caught), "error");
    } finally {
      setDeletingId(null);
    }
  };

  return (
    <section className="panel knowledge-page" aria-label="AI 知识库">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconInbox className="i-14" /> 知识库
          </span>
          <span className="knowledge-subtitle">人工确认、成功做法与失败教训的长期经验</span>
        </div>
        <div className="panel-actions">
          <label className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              value={draftQuery}
              placeholder="搜索标题、正文或标签"
              aria-label="搜索知识库"
              onChange={(event) => setDraftQuery(event.target.value)}
            />
          </label>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void load(query)}
            disabled={refreshing || loading}
          >
            {refreshing ? "刷新中…" : "刷新"}
          </button>
        </div>
      </div>

      <div className="knowledge-toolbar">
        <div className="knowledge-filters" role="group" aria-label="按知识类型筛选">
          {KIND_FILTERS.map((filter) => (
            <button
              key={filter.value || "all"}
              type="button"
              className={
                kind === filter.value
                  ? "knowledge-filter is-active"
                  : "knowledge-filter"
              }
              aria-pressed={kind === filter.value}
              onClick={() => setKind(filter.value)}
            >
              {filter.label}
            </button>
          ))}
        </div>
        <span className="knowledge-count">
          共 {entries.length} 条 · 显示 {visible.length} 条
        </span>
      </div>

      {error !== null && entries.length > 0 ? (
        <div className="knowledge-error" role="alert">
          <IconWarning className="i-14" />
          <span>读取失败：{error}（当前显示上一次成功结果）</span>
        </div>
      ) : null}

      <div className="knowledge-scroll">
        {loading && entries.length === 0 ? (
          <div className="knowledge-empty">
            <p>正在读取知识库…</p>
          </div>
        ) : error !== null && entries.length === 0 ? (
          <div className="knowledge-empty is-error">
            <span className="empty-icon">
              <IconWarning className="i-22" />
            </span>
            <h3>知识库读取失败</h3>
            <p>{error}</p>
            <button type="button" className="btn btn-soft" onClick={() => void load(query)}>
              重试
            </button>
          </div>
        ) : visible.length === 0 ? (
          <div className="knowledge-empty">
            <span className="empty-icon">
              <IconInbox className="i-22" />
            </span>
            <h3>{entries.length === 0 ? "知识库还是空的" : "没有匹配的知识"}</h3>
            <p>
              {entries.length === 0
                ? "成功回合沉淀做法，失败回合沉淀教训；也可以在 AI 对话里点「蒸馏本会话」人工确认后入库。"
                : "换个关键词，或切换上方的类型筛选。"}
            </p>
          </div>
        ) : (
          visible.map((entry) => {
            const tags = splitTags(entry.tags);
            return (
              <article className="knowledge-card" key={entry.id}>
                <div className="knowledge-card-head">
                  <span className="knowledge-kind" data-kind={entry.kind.trim().toLowerCase()}>
                    {knowledgeKindLabel(entry.kind)}
                  </span>
                  {entry.origin === "auto" ? (
                    <span
                      className="knowledge-origin"
                      title="回合结束后自动蒸馏：成功回合记做法，失败回合记教训"
                    >
                      自动
                    </span>
                  ) : null}
                  <h3 className="knowledge-title">{entry.title}</h3>
                  <button
                    type="button"
                    className="knowledge-delete"
                    title="删除这条知识"
                    aria-label={`删除知识 ${entry.title}`}
                    disabled={deletingId === entry.id}
                    onClick={() => void handleDelete(entry)}
                  >
                    <IconTrash className="i-14" />
                  </button>
                </div>

                <p className="knowledge-content">{entry.content}</p>

                <div className="knowledge-meta">
                  <span>更新 {formatUpdated(entry.updated_at)}</span>
                  <span>{entry.origin === "auto" ? "自动蒸馏" : "人工确认"}</span>
                  {entry.operator ? <span>操作员 {entry.operator}</span> : null}
                  <span title="被注入 AI 上下文的次数，不代表一定被模型采用">
                    引用 {entry.hit_count} 次 · 可信度 {entry.confidence}
                  </span>
                  {entry.last_hit_at > 0 ? (
                    <span>最近引用 {formatUpdated(entry.last_hit_at)}</span>
                  ) : null}
                  {entry.session_id ? (
                    <span className="mono" title={entry.session_id}>
                      来源会话 {shortSession(entry.session_id)}
                    </span>
                  ) : (
                    <span>手工录入</span>
                  )}
                </div>

                {tags.length > 0 ? (
                  <div className="knowledge-tags">
                    {tags.map((tag) => (
                      <span className="knowledge-tag" key={tag}>
                        #{tag}
                      </span>
                    ))}
                  </div>
                ) : null}
              </article>
            );
          })
        )}
      </div>
    </section>
  );
}