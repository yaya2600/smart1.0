// 蒸馏弹窗的状态机：加载、勾选、保存、关闭四条支线都收在这个钩子里。
//
// 组件只负责把返回值铺成 JSX，好处有两个：
// 1. 弹窗的时序问题（迟到响应、重复提交、保存中关闭）集中在一处，好审；
// 2. 后续把 knowledgeApi 换成 invoke 时，只改 request.ts，钩子不动。
//
// 生命周期约定：
// - `attempt` 每加一就重新发起蒸馏，重试按钮只是在推进这个计数；
// - 卸载或参数变化时置 `cancelled`，迟到的响应写进已卸载组件会被直接丢弃；
// - 保存成功后由外部回调关窗，钩子自己不调用 onClose，避免重复关闭。

import { useCallback, useEffect, useMemo, useState } from "react";
import {
  describeDistillError,
  isSavable,
  loadDistillCandidates,
  saveSelectedKnowledge,
} from "../../../lib/ai/distill/request";
import {
  allIndices,
  chosenEntries,
  toggleAllIndices,
  toggleIndex,
} from "../../../lib/ai/distill/selection";
import type { DistillCandidate, LoadPhase } from "../../../lib/ai/distill/types";

/** 空选择文案：勾了但没一条能入库时给出明确原因，而不是让按钮无反应。 */
const EMPTY_SELECTION_MESSAGE = "选中的条目缺少标题或正文，无法入库。";

/** 钩子入参。 */
export interface UseDistillStateOptions {
  /** 要蒸馏的会话 ID；变化即重新加载。 */
  sessionId: string;
  /** 供应商；null 表示服务端默认。 */
  provider: string | null;
  /** 模型；null 表示供应商默认。 */
  model: string | null;
  /** 保存成功后的回调，参数是实际写库条数；由组件负责提示与关窗。 */
  onSaved: (savedCount: number) => void;
  /** 关闭弹窗；Esc 且没有保存请求在途时调用。 */
  onClose: () => void;
}

/** 钩子返回值：组件只读取这里，不再自行维护任何状态。 */
export interface DistillState {
  /** 当前阶段，决定渲染进度、错误还是列表。 */
  phase: LoadPhase;
  /** 候选条目；`loading`/`error` 阶段恒为空数组。 */
  candidates: DistillCandidate[];
  /** 已勾选的下标集合；默认全选。 */
  selected: Set<number>;
  /** 蒸馏失败原因；仅 `error` 阶段有值。 */
  error: string | null;
  /** 保存请求是否在途。 */
  saving: boolean;
  /** 保存失败原因；成功后清空。 */
  saveError: string | null;
  /** 已勾选且可保存的条数，用于按钮文案与禁用判断。 */
  chosenCount: number;
  /** 是否全选，用于「全选」复选框的选中态。 */
  allSelected: boolean;
  /** 重试蒸馏：推进 attempt 触发重新加载。 */
  retry: () => void;
  /** 全选 / 取消全选。 */
  toggleAll: () => void;
  /** 单条勾选切换。 */
  toggleOne: (index: number) => void;
  /** 提交选中条目；保存中重复调用会被忽略。 */
  save: () => Promise<void>;
}

/** 把弹窗的全部状态与副作用收拢成一个可测试的钩子。 */
export function useDistillState(options: UseDistillStateOptions): DistillState {
  const { sessionId, provider, model, onSaved, onClose } = options;

  // loading=请求中；ready=拿到候选；error=蒸馏失败。
  const [phase, setPhase] = useState<LoadPhase>("loading");
  // 重试计数：变化时重新发起蒸馏。
  const [attempt, setAttempt] = useState(0);
  // 候选条目；只在 ready 阶段渲染。
  const [candidates, setCandidates] = useState<DistillCandidate[]>([]);
  // 选中的候选下标；默认全选。
  const [selected, setSelected] = useState<Set<number>>(new Set());
  // 蒸馏失败原因。
  const [error, setError] = useState<string | null>(null);
  // 保存请求进行中。
  const [saving, setSaving] = useState(false);
  // 保存失败原因。
  const [saveError, setSaveError] = useState<string | null>(null);

  // 打开、重试或切换会话/模型时发起蒸馏；关闭弹窗后丢弃迟到的结果。
  useEffect(() => {
    // 置位后任何异步回调都先检查它，防止写入已卸载组件的状态。
    let cancelled = false;
    setPhase("loading");
    setError(null);
    setCandidates([]);
    setSelected(new Set());

    void (async () => {
      try {
        const result = await loadDistillCandidates(sessionId, provider, model);
        if (cancelled) return;
        setCandidates(result.entries);
        setSelected(allIndices(result.entries.length));
        setPhase("ready");
      } catch (caught) {
        if (cancelled) return;
        setError(describeDistillError(caught));
        setPhase("error");
      }
    })();

    return () => {
      // 清理时只翻标记，不 setState：卸载后 setState 在 React 18 会被丢弃但会告警。
      cancelled = true;
    };
  }, [attempt, sessionId, provider, model]);

  // Esc 关闭：保存请求进行中不允许，避免请求结果丢失、出现「已入库但界面没关」的错觉。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !saving) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, saving]);

  // 实际可保存的条数：选中且标题、正文都不为空。
  const chosenCount = useMemo(
    () => chosenEntries(candidates, selected, isSavable).length,
    [candidates, selected],
  );

  // 全选态由条数与选中数直接比较得出，不额外存一份布尔值，避免两处状态不同步。
  const allSelected = candidates.length > 0 && selected.size === candidates.length;

  /** 全选 / 取消全选；空列表时按钮本来就是禁用态，这里再兜一次。 */
  const toggleAll = useCallback(() => {
    setSelected(() => toggleAllIndices(candidates.length, allSelected));
  }, [candidates.length, allSelected]);

  /** 单条勾选切换。 */
  const toggleOne = useCallback((index: number) => {
    setSelected((previous) => toggleIndex(previous, index));
  }, []);

  // 重试不改 phase：加载副作用会在同一批更新里把 phase 推回 loading，
  // 这样点完按钮界面立刻回到进度态，不会闪一下旧的错误提示。
  /** 推进重试计数；其余状态由加载副作用统一重置。 */
  const retry = useCallback(() => {
    setAttempt((value) => value + 1);
  }, []);

  /** 保存选中的候选；成功后交给外部回调收尾。 */
  const save = useCallback(async () => {
    // 连点保护：saving 是唯一闸门，按钮禁用只是视觉提示。
    if (saving) return;
    const entries = chosenEntries(candidates, selected, isSavable);
    if (entries.length === 0) {
      setSaveError(EMPTY_SELECTION_MESSAGE);
      return;
    }

    // 先清旧错误再进保存态，避免上一次的失败原因挂在界面上误导操作员。
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await saveSelectedKnowledge(sessionId, entries);
      onSaved(saved.length);
    } catch (caught) {
      setSaveError(describeDistillError(caught));
    } finally {
      // 无论成功失败都复位，否则一次失败会让按钮永久禁用。
      setSaving(false);
    }
  }, [saving, candidates, selected, sessionId, onSaved]);

  // 返回值逐项透传，不做二次包装：组件每次渲染都重新拿一份，React 的引用比较自然生效。
  return {
    phase,
    candidates,
    selected,
    error,
    saving,
    saveError,
    chosenCount,
    allSelected,
    retry,
    toggleAll,
    toggleOne,
    save,
  };
}