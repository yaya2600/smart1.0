//! 长期记忆的单条卡片：类型徽标、状态旗标、正文与元信息。
//!
//! 纯展示组件，删除动作由页面传进来；卡片不自己读仓库、不弹确认。

import { Button } from "../../../components/ui/button";
import { IconTrash } from "../../../components/icons";
import type { MemoryEntry } from "../../../lib/memoryApi";
import { FIXED_SCOPE_KEY, SOURCE_LABELS, formatTime, kindLabel, scopeLabel } from "./memoryData";

import { Card } from "../../../components/ui/card";
import { Badge, type BadgeTone } from "../../../components/ui/badge";
/** 单条卡片的入参。 */
export interface MemoryCardProps {
  /** 一条记忆的完整快照。 */
  entry: MemoryEntry;
  /** 该条是否正在删除；删除期间禁用按钮，防止连点。 */
  deleting: boolean;
  /** 软删除回调；页面负责调用命令与刷新列表。 */
  onDelete: (entry: MemoryEntry) => void;
}

/** 作用域展示：固定键且非主机/会话作用域时不重复显示 default。 */
function scopeText(entry: MemoryEntry): string {
  const name = scopeLabel(entry.scope);
  const needsKey = entry.scope_key !== FIXED_SCOPE_KEY || entry.scope === "agent" || entry.scope === "run";
  return needsKey ? `${name} · ${entry.scope_key}` : name;
}

/** 记忆类型 → 徽章色调。 */
function kindTone(kind: string): BadgeTone {
  switch (kind.trim().toLowerCase()) {
    case "procedure":
    case "outcome":
      return "success";
    case "lesson":
      return "warning";
    case "environment":
      return "danger";
    case "fact":
    case "preference":
      return "info";
    default:
      return "neutral";
  }
}

/** 单条记忆卡片。 */
export function MemoryCard(props: MemoryCardProps) {
  const { entry, deleting, onDelete } = props;
  // 三个状态旗标互不排斥：可能既被取代又被归档。
  const deleted = entry.deleted_at > 0;
  const superseded = entry.superseded_by !== null;
  const archived = entry.archived_at > 0;

  return (
    <Card as="article" className="knowledge-card">
      <div className="knowledge-card-head">
        <Badge tone={kindTone(entry.kind)} data-kind={entry.kind.trim().toLowerCase()}>
          {kindLabel(entry.kind)}
        </Badge>
        {deleted ? <Badge tone="danger">已删除</Badge> : null}
        {superseded ? <Badge tone="muted">已被取代</Badge> : null}
        {archived ? <Badge tone="warning">已归档</Badge> : null}
        <h3 className="knowledge-title">{entry.title}</h3>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          className="knowledge-delete"
          title={deleted ? "该条目已删除" : "软删除这条记忆"}
          aria-label={`删除记忆 ${entry.title}`}
          disabled={deleted || deleting}
          onClick={() => onDelete(entry)}
        >
          <IconTrash className="i-14" />
        </Button>
      </div>

      <p className="knowledge-content">{entry.content}</p>

      <div className="knowledge-meta">
        <span>{scopeText(entry)}</span>
        <span>来源 {SOURCE_LABELS[entry.source] ?? entry.source}</span>
        <span>{entry.trust === "trusted" ? "可信" : "不可信"}</span>
        <span>更新 {formatTime(entry.updated_at)}</span>
        <span title="被注入 AI 上下文的次数">
          引用 {entry.last_hit_at > 0 ? formatTime(entry.last_hit_at) : "从未"}
        </span>
        <span>置信度 {entry.confidence.toFixed(2)}</span>
        {deleted ? <span>删除于 {formatTime(entry.deleted_at)}</span> : null}
        {entry.provenance !== "" ? <span>证据 {entry.provenance}</span> : null}
        {entry.agent_id !== "" ? <span>主机 {entry.agent_id}</span> : null}
      </div>
    </Card>
  );
}
