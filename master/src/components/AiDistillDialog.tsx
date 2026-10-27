// 会话蒸馏弹窗：把当前 AI 会话提炼成候选知识，操作员勾选后才会入库。
//
// 安全边界：
// 1. 打开弹窗只调用蒸馏接口，接口本身不写库；
// 2. 默认全选候选，但必须再点「保存选中」才落库；
// 3. 没有标题或正文的候选不会被提交，避免把半截输出写进知识库。
import { useEffect, useMemo, useState } from "react";
import { useToast } from "../components/ui/toast";
import { parseHttpError } from "../lib/apiError";
import {
  distillSession,
  knowledgeKindLabel,
  saveKnowledge,
} from "../lib/knowledgeApi";
import type { NewKnowledge } from "../lib/knowledgeApi";
import { IconClose, IconInbox, IconWarning } from "./icons";

/** 弹窗入参。 */
export interface AiDistillDialogProps {
  /** 要蒸馏的 teamserver 会话 ID。 */
  sessionId: string;
  /** 当前会话选择的供应商；null 表示由服务端取默认值。 */
  provider: string | null;
  /** 当前会话选择的模型；null 表示由供应商取默认模型。 */
  model: string | null;
  /** 关闭弹窗；不会保存任何内容。 */
  onClose: () => void;
}

/** 弹窗加载阶段。 */
type LoadPhase = "loading" | "ready" | "error";

/** 把请求异常还原成可读中文。 */
function describeError(caught: unknown): string {
  const detail = parseHttpError(caught);
  return detail.message || "请求失败，请重试";
}

/** 判断候选是否有可入库的正文与标题。 */
function isSavable(entry: NewKnowledge): boolean {
  return entry.title.trim().length > 0 && entry.content.trim().length > 0;
}

/** 会话蒸馏弹窗。 */
export function AiDistillDialog({
  sessionId,
  provider,
  model,
  onClose,
}: AiDistillDialogProps) {
  const toast = useToast();

  // loading=请求中；ready=拿到候选；error=蒸馏失败。
  const [phase, setPhase] = useState<LoadPhase>("loading");
  // 重试计数：变化时重新发起蒸馏。
  const [attempt, setAttempt] = useState(0);
  // 候选条目；只在 ready 阶段渲染。
  const [candidates, setCandidates] = useState<NewKnowledge[]>([]);
  // 选中的候选下标；默认全选。
  const [selected, setSelected] = useState<Set<number>>(new Set());
  // 蒸馏失败原因。
  const [error, setError] = useState<string | null>(null);
  // 保存请求进行中。
  const [saving, setSaving] = useState(false);
  // 保存失败原因。
  const [saveError, setSaveError] = useState<string | null>(null);

  // 打开或重试时发起蒸馏；关闭弹窗后丢弃迟到的结果。
  useEffect(() => {
    let cancelled = false;
    setPhase("loading");
    setError(null);
    setCandidates([]);
    setSelected(new Set());

    void (async () => {
      try {
        const result = await distillSession(
          sessionId,
          provider ?? undefined,
          model ?? undefined,
        );
        if (cancelled) return;
        setCandidates(result.entries);
        setSelected(new Set(result.entries.map((_, index) => index)));
        setPhase("ready");
      } catch (caught) {
        if (cancelled) return;
        setError(describeError(caught));
        setPhase("error");
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [attempt, sessionId, provider, model]);

  // Esc 关闭：保存请求进行中不允许，避免请求结果丢失。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !saving) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, saving]);

  // 实际可保存的条数：选中且标题、正文都不为空。
  const chosenCount = useMemo(
    () => candidates.filter((entry, index) => selected.has(index) && isSavable(entry)).length,
    [candidates, selected],
  );

  const allSelected = candidates.length > 0 && selected.size === candidates.length;

  /** 全选/取消全选。 */
  const toggleAll = () => {
    setSelected(
      allSelected ? new Set<number>() : new Set(candidates.map((_, index) => index)),
    );
  };

  /** 单条勾选切换。 */
  const toggleOne = (index: number) => {
    setSelected((previous) => {
      const next = new Set(previous);
      if (next.has(index)) {
        next.delete(index);
      } else {
        next.add(index);
      }
      return next;
    });
  };

  /** 保存选中的候选；成功后关闭弹窗。 */
  const handleSave = async () => {
    if (saving) return;
    const entries = candidates.filter(
      (entry, index) => selected.has(index) && isSavable(entry),
    );
    if (entries.length === 0) {
      setSaveError("选中的条目缺少标题或正文，无法入库。");
      return;
    }

    setSaving(true);
    setSaveError(null);
    try {
      const saved = await saveKnowledge(sessionId, entries);
      toast(`已收入知识库：${saved.length} 条`, "success");
      onClose();
    } catch (caught) {
      setSaveError(describeError(caught));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="overlay modal-overlay is-open" role="presentation">
      <div
        className="dialog approval-dialog distill-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="aiDistillTitle"
        aria-describedby="aiDistillDesc"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconInbox className="i-18" />
            </span>
            <div>
              <h2 id="aiDistillTitle">蒸馏本会话</h2>
              <p id="aiDistillDesc">
                模型只提炼候选，不会自动写入。勾选要保留的条目后再点保存。
              </p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭蒸馏弹窗"
            title="关闭（不会保存）"
            onClick={onClose}
            disabled={saving}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="distill-meta">
          <span>
            模型 <strong className="mono">{model || "供应商默认"}</strong>
          </span>
          <span>
            候选 <strong>{candidates.length}</strong> 条
          </span>
        </div>

        {phase === "loading" ? (
          <div className="distill-state">
            <span className="distill-spinner" aria-hidden="true" />
            <p>正在读取会话历史并提炼，请稍候…</p>
          </div>
        ) : null}

        {phase === "error" ? (
          <div className="distill-state is-error" role="alert">
            <IconWarning className="i-18" />
            <p>{error}</p>
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => setAttempt((value) => value + 1)}
            >
              重试
            </button>
          </div>
        ) : null}

        {phase === "ready" && candidates.length === 0 ? (
          <div className="distill-state">
            <p>本次会话没有提炼出可复用的知识。换一个信息更完整的会话再试。</p>
          </div>
        ) : null}

        {phase === "ready" && candidates.length > 0 ? (
          <>
            <div className="distill-head-row">
              <label className="distill-check-all">
                <input
                  type="checkbox"
                  checked={allSelected}
                  onChange={toggleAll}
                  disabled={saving}
                />
                <span>
                  全选（已选 {selected.size} 条，其中可保存 {chosenCount} 条）
                </span>
              </label>
            </div>

            <div className="distill-list">
              {candidates.map((entry, index) => (
                <label className="distill-item" key={`${entry.title}-${index}`}>
                  <input
                    className="distill-check"
                    type="checkbox"
                    checked={selected.has(index)}
                    onChange={() => toggleOne(index)}
                    disabled={saving}
                  />
                  <div className="distill-main">
                    <div className="distill-item-head">
                      <span className="knowledge-kind" data-kind={entry.kind.trim().toLowerCase()}>
                        {knowledgeKindLabel(entry.kind)}
                      </span>
                      <span className="distill-title">{entry.title || "（无标题）"}</span>
                    </div>
                    <p className="distill-content">{entry.content || "（无正文）"}</p>
                    {entry.tags.trim() ? (
                      <p className="distill-tags">{entry.tags}</p>
                    ) : null}
                  </div>
                </label>
              ))}
            </div>
          </>
        ) : null}

        {saveError !== null ? (
          <p className="approval-error" role="alert">
            {saveError}
          </p>
        ) : null}

        <div className="dialog-foot">
          <button
            type="button"
            className="btn btn-soft"
            onClick={onClose}
            disabled={saving}
          >
            取消
          </button>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => void handleSave()}
            disabled={saving || chosenCount === 0}
          >
            {saving ? "保存中…" : `保存选中（${chosenCount} 条）`}
          </button>
        </div>
      </div>
    </div>
  );
}