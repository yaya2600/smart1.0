// 候选列表：全选行 + 每条候选的勾选卡片。
//
// 交互约定：
// 1. 整张卡片就是一个 <label>，点正文任意位置即可切换勾选，减少精确点击；
// 2. 保存请求在途时所有复选框禁用，避免提交瞬间改选中集；
// 3. 标题或正文为空的条目照常展示（带占位文案），但保存时会被过滤掉，
//    这样操作员能看见模型「吐了什么」，而不是凭空少一条。

import { knowledgeKindLabel } from "../../../lib/ai/distill/request";
import type { DistillCandidate } from "../../../lib/ai/distill/types";
import { Checkbox } from "../../../components/ui/checkbox";

/** 标题为空时的占位文案；保留条目本身，让操作员知道这条不合格。 */
const EMPTY_TITLE_PLACEHOLDER = "（无标题）";

/** 正文为空时的占位文案；同上，仅用于展示。 */
const EMPTY_CONTENT_PLACEHOLDER = "（无正文）";

/** 候选列表入参。 */
export interface CandidateListProps {
  /** 候选条目，顺序即服务端返回顺序。 */
  candidates: DistillCandidate[];
  /** 已勾选下标集合。 */
  selected: Set<number>;
  /** 是否全选，用于「全选」复选框选中态。 */
  allSelected: boolean;
  /** 已勾选且可保存的条数，只用于全选行的计数文案。 */
  chosenCount: number;
  /** 保存请求在途。 */
  saving: boolean;
  /** 全选 / 取消全选。 */
  onToggleAll: () => void;
  /** 单条切换。 */
  onToggleOne: (index: number) => void;
}

/** 全选行与候选卡片列表。 */
export function CandidateList(props: CandidateListProps) {
  return (
    <>
      {/* 全选行：是否全选由父级算好传入，这里只负责展示与回调。 */}
      <div className="distill-head-row">
        <label className="inline-flex items-center gap-2 text-[11px] text-text-2">
          <Checkbox
            checked={props.allSelected}
            onCheckedChange={() => props.onToggleAll()}
            disabled={props.saving}
            aria-label="全选候选"
          />
          <span>
            全选（已选 {props.selected.size} 条，其中可保存 {props.chosenCount} 条）
          </span>
        </label>
      </div>

      <div className="distill-list">
        {props.candidates.map((entry, index) => (
          // key 用标题+下标：标题可能重复，下标保证同一次渲染内唯一。
          <label className="distill-item" key={`${entry.title}-${index}`}>
            {/* 勾选框与卡片是同一层级的两个元素，点卡片任意位置都走 label 的默认行为。 */}
            <Checkbox
              className="mt-0.5 flex-none"
              checked={props.selected.has(index)}
              onCheckedChange={() => props.onToggleOne(index)}
              disabled={props.saving}
              aria-label={`选择候选 ${index + 1}`}
            />
            {/* 右侧正文区：类型徽标 + 标题一行，正文与标签各自成段。 */}
            <div className="distill-main">
              <div className="distill-item-head">
                {/* data-kind 供样式按类型着色，取值统一小写，未知类型由映射回落到「事实」。 */}
                <span className="knowledge-kind" data-kind={entry.kind.trim().toLowerCase()}>
                  {knowledgeKindLabel(entry.kind)}
                </span>
                <span className="distill-title">{entry.title || EMPTY_TITLE_PLACEHOLDER}</span>
              </div>
              {/* 正文可能很长，样式侧用多行截断，不在数据层裁剪，避免提交内容与展示不一致。 */}
              <p className="distill-content">{entry.content || EMPTY_CONTENT_PLACEHOLDER}</p>
              {/* 标签为空时不渲染整行，避免列表出现空白段落。 */}
              {entry.tags.trim() ? <p className="distill-tags">{entry.tags}</p> : null}
            </div>
          </label>
        ))}
      </div>
    </>
  );
}
