// AI 预算区：档位下拉 + 三个数字输入。
//
// 单独成文件的原因：ModelTab 已接近单文件 300 非空行的上限，而这里只是受控
// 表单，不取数、不校验、不保存 —— 状态与提交都留在 ModelTab，本组件只负责
// 把草稿画出来并把改动回传。

import { Input } from "../../components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { BUDGET_TIER_OPTIONS } from "./budgetDraft";
import type { BudgetDraft } from "./budgetDraft";

/** 预算区入参。 */
interface BudgetSectionProps {
  /** 当前预算草稿 */
  draft: BudgetDraft;
  /** 单字段改动回传；由父组件浅合并进 state */
  onChange: (patch: Partial<BudgetDraft>) => void;
}

/** 当前档位的用途说明；找不到时给一句兜底文案。 */
function tierHint(tier: BudgetDraft["contextTier"]): string {
  const option = BUDGET_TIER_OPTIONS.find((item) => item.value === tier);
  return option?.hint ?? "档位决定单次请求可用的上下文窗口";
}

/** 预算设置区。 */
export function BudgetSection({ draft, onChange }: BudgetSectionProps) {
  return (
    <section className="system-group" aria-label="AI 预算">
      <h3 className="system-heading">AI 预算</h3>
      <div className="field" style={{ maxWidth: 360 }}>
        <span className="field-label">上下文档位</span>
        <Select
          value={draft.contextTier}
          onValueChange={(value) =>
            onChange({ contextTier: value === "extended" || value === "deep" ? value : "standard" })
          }
        >
          <SelectTrigger>
            <SelectValue placeholder="选择档位" />
          </SelectTrigger>
          <SelectContent>
            {BUDGET_TIER_OPTIONS.map((option) => (
              <SelectItem key={option.value} value={option.value}>
                {option.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <p className="form-hint">
          {tierHint(draft.contextTier)}；实际还会被模型的上下文窗口取下限。
        </p>
      </div>
      <div className="field-row is-three">
        <label className="field">
          <span className="field-label">上下文窗口上限</span>
          <Input
            type="number"
            min={1}
            inputMode="numeric"
            value={draft.maxContextTokens}
            onChange={(event) => onChange({ maxContextTokens: event.target.value })}
          />
          <p className="form-hint">token；留空回落默认值</p>
        </label>
        <label className="field">
          <span className="field-label">单轮 token 上限</span>
          <Input
            type="number"
            min={1}
            inputMode="numeric"
            value={draft.maxRunTokens}
            onChange={(event) => onChange({ maxRunTokens: event.target.value })}
          />
          <p className="form-hint">一次 run 累计输入 + 输出 + 缓存命中；超限立即停止</p>
        </label>
        <label className="field">
          <span className="field-label">单轮费用上限</span>
          <Input
            type="number"
            min={0}
            step="0.01"
            inputMode="decimal"
            value={draft.maxRunCostUsd}
            onChange={(event) => onChange({ maxRunCostUsd: event.target.value })}
          />
          <p className="form-hint">美元；留空 = 不限，不启用费用闸门</p>
        </label>
      </div>
    </section>
  );
}
