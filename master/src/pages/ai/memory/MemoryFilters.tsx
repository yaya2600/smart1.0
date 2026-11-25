//! 长期记忆的筛选条与手工补录表单。
//!
//! 表单状态留在组件内部：页面只接收一次提交，不需要知道输入过程，
//! 索引文件因此只保留取数与编排。筛选值与列表数据仍由页面持有。

import { useState } from "react";
import { Button } from "../../../components/ui/button";
import { Checkbox } from "../../../components/ui/checkbox";
import { Input } from "../../../components/ui/input";
import { Textarea } from "../../../components/ui/textarea";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../../components/ui/select";
import type { MemoryKind } from "../../../lib/memoryApi";
import { KIND_LABELS, KIND_OPTIONS, SCOPE_FILTERS, needsScopeKey, type ScopeFilter } from "./memoryData";

/** 手工补录提交的字段；作用域、作用域键与来源由页面补齐。 */
export interface MemoryDraft {
  /** 标题；同作用域同标题会覆盖旧值。 */
  title: string;
  /** 正文，纯文本。 */
  content: string;
  /** 记忆类型。 */
  kind: MemoryKind;
  /** 证据来源说明，可空串。 */
  provenance: string;
}

/** 筛选条与补录表单的入参。 */
export interface MemoryFiltersProps {
  /** 当前作用域筛选。 */
  scope: ScopeFilter;
  /** 切换作用域筛选。 */
  onScopeChange: (value: ScopeFilter) => void;
  /** 目标 ID（agent_id 或 run_id）草稿值。 */
  scopeKey: string;
  /** 更新目标 ID。 */
  onScopeKeyChange: (value: string) => void;
  /** 是否把已删除的历史版本并进列表。 */
  includeDeleted: boolean;
  /** 切换「含已删除」。 */
  onIncludeDeletedChange: (value: boolean) => void;
  /** 当前取到的条目总数。 */
  total: number;
  /** 关键词过滤后的可见条数。 */
  visible: number;
  /** 是否正在刷新（不是首次加载）。 */
  refreshing: boolean;
  /** 手动刷新。 */
  onRefresh: () => void;
  /** 当前筛选能否写入；「全部」没有唯一作用域。 */
  canWrite: boolean;
  /** 补录表单尾部的写入目标说明。 */
  writeHint: string;
  /** 是否正在写入。 */
  saving: boolean;
  /** 提交补录；由页面调用命令并决定是否刷新。 */
  onSubmitDraft: (draft: MemoryDraft) => void;
}

/** 筛选条 + 可折叠的手工补录表单。 */
export function MemoryFilters(props: MemoryFiltersProps) {
  const {
    scope,
    onScopeChange,
    scopeKey,
    onScopeKeyChange,
    includeDeleted,
    onIncludeDeletedChange,
    total,
    visible,
    refreshing,
    onRefresh,
    canWrite,
    writeHint,
    saving,
    onSubmitDraft,
  } = props;

  // 表单是否展开；收起不丢已填内容，方便改完作用域再提交。
  const [showForm, setShowForm] = useState(false);
  const [title, setTitle] = useState("");
  const [content, setContent] = useState("");
  const [kind, setKind] = useState<MemoryKind>("fact");
  const [provenance, setProvenance] = useState("");

  return (
    <>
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
                  onClick={() => onScopeChange(filter.value)}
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
              onChange={(event) => onScopeKeyChange(event.target.value)}
            />
          ) : null}

          <label className="settings-check-line memory-deleted-toggle">
            <Checkbox
              checked={includeDeleted}
              onCheckedChange={(value) => onIncludeDeletedChange(value === true)}
            />
            <span>含已删除</span>
          </label>
        </div>

        <div className="memory-toolbar-actions">
          <span className="knowledge-count">
            {refreshing ? "刷新中…" : `共 ${total} 条 · 显示 ${visible} 条`}
          </span>
          <Button type="button" size="sm" variant="soft" disabled={refreshing} onClick={onRefresh}>
            {refreshing ? "刷新中…" : "刷新"}
          </Button>
          <Button
            type="button"
            size="sm"
            variant={showForm ? "ghost" : "default"}
            disabled={!canWrite}
            title={canWrite ? undefined : "先选一个具体作用域才能补录"}
            onClick={() => setShowForm((previous) => !previous)}
          >
            {showForm ? "收起补录" : "手工补录"}
          </Button>
        </div>
      </div>

      {showForm && canWrite ? (
        <div className="memory-form">
          <div className="memory-form-grid">
            <Input
              value={title}
              placeholder="标题；同作用域同标题会覆盖旧值"
              aria-label="记忆标题"
              onChange={(event) => setTitle(event.target.value)}
            />
            <Select value={kind} onValueChange={(value) => setKind(value as MemoryKind)}>
              <SelectTrigger className="memory-kind-select" aria-label="记忆类型">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {KIND_OPTIONS.map((option) => (
                  <SelectItem key={option} value={option}>
                    {KIND_LABELS[option]}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <Textarea
            className="memory-form-content"
            value={content}
            placeholder="正文；写清楚结论与适用条件"
            aria-label="记忆正文"
            onChange={(event) => setContent(event.target.value)}
          />
          <div className="memory-form-grid">
            <Input
              value={provenance}
              placeholder="证据来源（可空）"
              aria-label="证据来源"
              onChange={(event) => setProvenance(event.target.value)}
            />
            <div className="memory-form-foot">
              <span className="form-hint">{writeHint}</span>
              <Button
                type="button"
                size="sm"
                disabled={saving}
                onClick={() => onSubmitDraft({ title, content, kind, provenance })}
              >
                {saving ? "写入中…" : "写入记忆"}
              </Button>
            </div>
          </div>
        </div>
      ) : null}
    </>
  );
}
