// 蒸馏弹窗的外壳：标题栏、元信息行、底部按钮组。
//
// 三个小块都不持有状态，全部由外部传入：这样弹窗主体可以专注在
// 「加载—勾选—保存」这条主线上，外壳改动也不会牵动状态机。
//
// 交互约定：
// 1. 保存中禁用关闭与取消，避免请求结果丢失；
// 2. 保存按钮文案带可入库条数，操作员不用自己数；
// 3. 关闭按钮的 title 明确写「不会保存」，降低误操作预期。

import { IconClose, IconInbox } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "../../../components/ui/dialog";

/** 顶栏入参：标题固定，只有模型名与候选数随状态变化。 */
export interface DistillHeadProps {
  /** 实际使用的模型名；空串表示供应商默认。 */
  modelLabel: string;
  /** 候选条数；加载中为 0。 */
  candidateCount: number;
  /** 保存请求在途，用于禁用关闭按钮。 */
  saving: boolean;
  /** 关闭弹窗；不会保存任何内容。 */
  onClose: () => void;
}

/** 弹窗顶栏：图标、说明文案与关闭按钮。 */
export function DistillHead(props: DistillHeadProps) {
  return (
    <>
      {/* 顶栏复用通用弹窗类名，保证图标、标题、关闭按钮与其他对话框视觉一致。 */}
      <DialogHeader>
        <div className="flex items-start gap-3">
          <span
            className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
            aria-hidden="true"
          >
            <IconInbox className="i-18" />
          </span>
          <div>
            {/* 标题与说明的 id 供 aria-labelledby / aria-describedby 引用，改名要同步改弹窗外壳。 */}
            <DialogTitle id="aiDistillTitle">蒸馏本会话</DialogTitle>
            <DialogDescription id="aiDistillDesc">
              模型只提炼候选，不会自动写入。勾选要保留的条目后再点保存。
            </DialogDescription>
          </div>
        </div>
        {/* 关闭按钮在保存中禁用：请求已经发出，此时关窗只会让操作员以为没保存成功。 */}
        <Button
          variant="ghost"
          size="icon"
          type="button"
          aria-label="关闭蒸馏弹窗"
          title="关闭（不会保存）"
          onClick={props.onClose}
          disabled={props.saving}
        >
          <IconClose className="i-16" />
        </Button>
      </DialogHeader>

      {/* 元信息行：模型名可能为空（供应商默认），候选条数在加载阶段恒为 0。 */}
      <div className="distill-meta">
        <span>
          {/* 模型名为空说明走供应商默认，不显示空尖括号。 */}
          模型 <strong className="mono">{props.modelLabel}</strong>
        </span>
        <span>
          候选 <strong>{props.candidateCount}</strong> 条
        </span>
      </div>
    </>
  );
}

/** 底栏入参。 */
export interface DistillFootProps {
  /** 已勾选且可保存的条数；为 0 时保存按钮禁用。 */
  chosenCount: number;
  /** 保存请求在途。 */
  saving: boolean;
  /** 关闭弹窗。 */
  onClose: () => void;
  /** 提交保存；调用方负责防重入。 */
  onSave: () => void;
}

/** 弹窗底栏：取消与保存。 */
export function DistillFoot(props: DistillFootProps) {
  return (
    // 底栏固定两键：取消不保存，保存只提交通过校验的条目。
    <DialogFooter>
      {/* 取消与顶栏关闭等价，都会丢弃内存里的候选，不触发任何写库。 */}
      <Button variant="soft" type="button" onClick={props.onClose} disabled={props.saving}>
        取消
      </Button>
      {/* 保存按钮的可点条件：不在保存中，且至少有一条可入库的候选。 */}
      <Button
        variant="primary"
        type="button"
        onClick={props.onSave}
        disabled={props.saving || props.chosenCount === 0}
      >
        {props.saving ? "保存中…" : `保存选中（${props.chosenCount} 条）`}
      </Button>
    </DialogFooter>
  );
}
