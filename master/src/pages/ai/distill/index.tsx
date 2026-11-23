// 会话蒸馏弹窗的组件入口：只做「状态钩子 → JSX」的拼装。
//
// 拆分来源：原 AiDistillDialog.tsx 同时承担请求、状态机、列表渲染和外壳四件事，
// 单文件超过 300 行且注释密度不足。现在职责按如下切分：
// - useDistillState.ts：状态与副作用（加载、勾选、保存、Esc 关闭）；
// - DialogChrome.tsx：顶栏与底栏；
// - StatusBlock.tsx：加载 / 失败 / 空结果三态；
// - CandidateList.tsx：全选行与候选卡片。
// 本文件保留原来的 DOM 结构与类名，外部调用方无感知。
//
// 安全边界：本组件不发起任何写库请求，「保存选中」是唯一落库动作，
// 且必须由操作员点击；没有任何自动确认路径。

import { useCallback } from "react";
import { useToast } from "../../../components/ui/toast";
import { Dialog, DialogContent } from "../../../components/ui/dialog";
import type { AiDistillDialogProps } from "../../../lib/ai/distill/types";
import { CandidateList } from "./CandidateList.tsx";
import { DistillFoot, DistillHead } from "./DialogChrome.tsx";
import { DistillStatus } from "./StatusBlock.tsx";
import { useDistillState } from "./useDistillState.ts";

/** 模型名为空时展示的文案：null 表示由供应商取默认模型。 */
const DEFAULT_MODEL_LABEL = "供应商默认";

/** 会话蒸馏弹窗。 */
export function AiDistillDialog({ sessionId, provider, model, onClose }: AiDistillDialogProps) {
  const toast = useToast();

  // 保存成功的收尾：先提示条数再关窗，顺序不能反——关窗后 Toast 仍会显示，
  // 但先提示能让操作员在弹窗消失前看到确认。
  // 依赖里带 onClose：父级每次渲染都会给新函数，这里跟着更新引用，避免拿到过期闭包。
  const handleSaved = useCallback(
    (savedCount: number) => {
      toast(`已收入知识库：${savedCount} 条`, "success");
      onClose();
    },
    [toast, onClose],
  );

  // 钩子持有全部可变状态；本组件每次渲染都从它取最新的视图模型。
  const state = useDistillState({ sessionId, provider, model, onClose, onSaved: handleSaved });

  // 候选列表只在 ready 且有内容时出现，其余情况交给状态块兜底。
  // 这里不额外判断 phase === "error"：错误态下 candidates 已被清空，条件自然为假。
  const showList = state.phase === "ready" && state.candidates.length > 0;

  return (
    // 点击遮罩不关闭：避免误触丢掉刚拿到的候选；保存中连 Esc 也不响应。
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !state.saving) onClose();
      }}
    >
      <DialogContent
        className="max-w-[760px]"
        showCloseButton={false}
        aria-busy={state.saving}
        onPointerDownOutside={(event) => event.preventDefault()}
      >
        {/* 顶栏只读展示模型与候选数，不参与状态流转。 */}
        <DistillHead
          modelLabel={model || DEFAULT_MODEL_LABEL}
          candidateCount={state.candidates.length}
          saving={state.saving}
          // 关闭与取消走同一条路径，都不写库。
          onClose={onClose}
        />

        {/* 三态互斥：加载中 / 失败 / 空结果，由状态块内部判定。 */}
        <DistillStatus
          phase={state.phase}
          error={state.error}
          hasCandidates={state.candidates.length > 0}
          onRetry={state.retry}
        />

        {/* 只有 ready 且有候选时才铺列表；全选、勾选、保存都从这里的回调出去。 */}
        {showList ? (
          <CandidateList
            candidates={state.candidates}
            selected={state.selected}
            allSelected={state.allSelected}
            chosenCount={state.chosenCount}
            saving={state.saving}
            onToggleAll={state.toggleAll}
            onToggleOne={state.toggleOne}
          />
        ) : null}

        {/* 保存失败原因独立于加载失败展示：候选还在，操作员可以直接重试保存。 */}
        {state.saveError !== null ? (
          <p className="inline-error-note" role="alert">
            {state.saveError}
          </p>
        ) : null}

        {/* 底栏按钮的可点条件由状态机给出，组件不再二次判断。 */}
        <DistillFoot
          chosenCount={state.chosenCount}
          saving={state.saving}
          // 关闭与取消走同一条路径，都不写库。
          onClose={onClose}
          // 用 void 吞掉 Promise：保存失败已由状态机写进 saveError，这里不需要再处理。
          onSave={() => void state.save()}
        />
      </DialogContent>
    </Dialog>
  );
}
