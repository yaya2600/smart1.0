// 长期记忆页面：编排作用域筛选、关键词过滤、软删与手工补录。
//
// 数据只走 lib/memoryApi.ts 的四个 Tauri 命令，页面里没有 fetch / XHR / WebSocket。
// 取数与历史合并交给 useMemoryList，筛选条与补录表单交给 MemoryFilters，
// 本文件只保留状态、回调和布局。
import { useEffect, useMemo, useRef, useState } from "react";
import { Button } from "../../../components/ui/button";
import { PanelActions, PanelHeader, PanelSearch, PanelTitle, PanelTitleGroup } from "../../../components/ui/panel-header";
import { Input } from "../../../components/ui/input";
import { IconInbox, IconSearch, IconWarning } from "../../../components/icons";
import { useToast } from "../../../components/ui/toast";
import { deleteMemory, writeMemory, type MemoryEntry, type MemoryScope } from "../../../lib/memoryApi";
import { MemoryCard } from "./MemoryCard";
import { MemoryFilters, type MemoryDraft } from "./MemoryFilters";
import {
  FILTER_DEBOUNCE_MS,
  FIXED_SCOPE_KEY,
  errorText,
  needsScopeKey,
  scopeLabel,
  type ScopeFilter,
} from "./memoryData";
import { useMemoryList } from "./useMemoryList";

import { EmptyState } from "../../../components/ui/empty-state";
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

  // 正在删除的条目 ID；删除期间禁用该行按钮。
  const [deletingId, setDeletingId] = useState<number | null>(null);
  // 手工补录写入中。
  const [saving, setSaving] = useState(false);

  // 「全部」缺目标 ID 的提示只弹一次，避免每次刷新都弹。
  const warnedRef = useRef("");

  const { entries, loading, refreshing, error, reload } = useMemoryList();

  // 输入防抖：停止输入 320ms 后才更新过滤词。
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(draftQuery.trim()), FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [draftQuery]);

  // 作用域、目标 ID、含已删除变化时重新取数。
  useEffect(() => {
    void reload(scope, scopeKey, includeDeleted);
  }, [scope, scopeKey, includeDeleted, reload]);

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
  const writeScope = scope === "all" ? null : scope;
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
      await reload(scope, scopeKey, includeDeleted);
    } catch (caught) {
      toast(errorText(caught), "error");
    } finally {
      setDeletingId(null);
    }
  };

  /** 手工补录：只写 user / trusted，操作员固定 local。 */
  const handleCreate = async (draft: MemoryDraft) => {
    if (writeScope === null) {
      toast("先在「全部」以外的页签选择具体作用域", "warn");
      return;
    }
    const title = draft.title.trim();
    const content = draft.content.trim();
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
          kind: draft.kind,
          confidence: null,
          provenance: draft.provenance.trim(),
          source_run_id: "",
        },
        source: "user",
        trust: "trusted",
        operator: "local",
      });
      toast("已写入记忆", "info");
      await reload(scope, scopeKey, includeDeleted);
    } catch (caught) {
      toast(errorText(caught), "error");
    } finally {
      setSaving(false);
    }
  };
  return (
    <section className="panel knowledge-page" aria-label="长期记忆">
      <PanelHeader>
        <PanelTitleGroup>
          <PanelTitle>
            <IconInbox className="i-14" /> 长期记忆
          </PanelTitle>
          <span className="knowledge-subtitle">按作用域隔离的事实、偏好、流程与教训；工具写入默认不可信</span>
        </PanelTitleGroup>
        <PanelActions>
          <PanelSearch className="flex-none w-[150px]">
            <IconSearch className="i-14" />
            <Input
              value={draftQuery}
              placeholder="搜索标题、正文或类型"
              aria-label="搜索长期记忆"
              onChange={(event) => setDraftQuery(event.target.value)}
            />
          </PanelSearch>
        </PanelActions>
      </PanelHeader>

      <MemoryFilters
        scope={scope}
        onScopeChange={setScope}
        scopeKey={scopeKey}
        onScopeKeyChange={setScopeKey}
        includeDeleted={includeDeleted}
        onIncludeDeletedChange={setIncludeDeleted}
        total={entries.length}
        visible={visible.length}
        refreshing={refreshing}
        onRefresh={() => void reload(scope, scopeKey, includeDeleted)}
        canWrite={writeScope !== null}
        writeHint={writeScope === null ? "" : `写入 ${scopeLabel(writeScope)} · ${writeKey} · 人工 / 可信`}
        saving={saving}
        onSubmitDraft={(draft) => void handleCreate(draft)}
      />

      {error !== null && entries.length > 0 ? (
        <div className="knowledge-error" role="alert">
          <IconWarning className="i-14" />
          <span>读取失败：{error}（当前显示上一次成功结果）</span>
        </div>
      ) : null}

      <div className="knowledge-scroll">
        {loading && entries.length === 0 ? (
          <EmptyState className="knowledge-empty">
            <p>正在读取长期记忆…</p>
          </EmptyState>
        ) : error !== null && entries.length === 0 ? (
          <EmptyState className="knowledge-empty is-error">
            <span className="empty-icon">
              <IconWarning className="i-22" />
            </span>
            <h3>长期记忆读取失败</h3>
            <p>{error}</p>
            <Button variant="soft" type="button" onClick={() => void reload(scope, scopeKey, includeDeleted)}>
              重试
            </Button>
          </EmptyState>
        ) : missingTarget ? (
          <EmptyState className="knowledge-empty">
            <span className="empty-icon">
              <IconInbox className="i-22" />
            </span>
            <h3>先填写目标 ID</h3>
            <p>
              {scope === "agent"
                ? "主机作用域按 agent_id 隔离，填写后才会读取该主机的记忆。"
                : "本次会话作用域按 run_id 隔离，填写后才会读取该会话的记忆。"}
            </p>
          </EmptyState>
        ) : visible.length === 0 ? (
          <EmptyState className="knowledge-empty">
            <span className="empty-icon">
              <IconInbox className="i-22" />
            </span>
            <h3>{entries.length === 0 ? "这个作用域还没有记忆" : "没有匹配的记忆"}</h3>
            <p>
              {entries.length === 0
                ? "AI 在工具调用与回合结束时会沉淀记忆；也可以点「手工补录」自己写入事实。"
                : "换个关键词，或切换上方的作用域筛选。"}
            </p>
          </EmptyState>
        ) : (
          visible.map((entry) => (
            <MemoryCard
              key={entry.id}
              entry={entry}
              deleting={deletingId === entry.id}
              onDelete={(target) => void handleDelete(target)}
            />
          ))
        )}
      </div>
    </section>
  );
}
