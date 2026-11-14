// 确认弹窗的「操作摘要 + 动作明细」区。
//
// 明细是操作员做决定的唯一依据，所以这里不做任何裁剪：
// 参数原样序列化后放进 <pre>，超长内容交给样式侧滚动，
// 避免「界面截断、实际执行完整命令」这种前后不一致。
//
// 展示约定：
// 1. 摘要为空时给出明确警告，而不是留白让操作员以为没有摘要就是安全；
// 2. 参数为 null / undefined 时不渲染 <pre>，否则会出现空的代码块；
// 3. 序号从 1 开始，与操作员口头核对时的顺序一致。

import type { PendingView } from "../../../lib/aiRunTypes";

/** JSON 缩进空格数；固定 2 格便于人工核对嵌套参数。 */
const ARGS_INDENT_SPACES = 2;

/** 摘要缺失时的兜底文案；语气必须提醒操作员谨慎，而不是中性的「无」。 */
const MISSING_SUMMARY_TEXT = "服务端未提供摘要，请谨慎确认。";


/** 把参数格式化成可读 JSON；循环引用等无法序列化的情况退回字符串。 */
function formatArgs(args: unknown): string {
  try {
    return JSON.stringify(args, null, ARGS_INDENT_SPACES) ?? String(args);
  } catch {
    // JSON.stringify 遇到循环引用或 BigInt 会抛异常，此时至少让操作员看到原值。
    return String(args);
  }
}

/** 明细区入参。 */
export interface ConfirmItemsProps {
  /** 服务端返回的待确认批次；只读。 */
  pending: PendingView;
}

/** 操作摘要与逐条明细。 */
export function ConfirmItems(props: ConfirmItemsProps) {
  const { pending } = props;

  return (
    <>
      {/* 摘要区：一句话说明这批动作要干什么，是快速判断的第一入口。 */}
      <div className="approval-summary">
        <span className="approval-block-title">操作摘要</span>
        <p>{pending.summary || MISSING_SUMMARY_TEXT}</p>
      </div>

      {/* 明细为空时整块不渲染：服务端未给明细，画一个空列表只会误导。 */}
      {pending.items.length > 0 ? (
        <div className="ai-confirm-list" aria-label="待确认动作明细">
          {pending.items.map((item, index) => (
            // key 用工具名 + 下标：同一批次里工具名可能重复，下标保证唯一。
            <div className="ai-confirm-item" key={`${item.tool}-${index}`}>
              <div className="ai-confirm-item-head">
                {/* 序号是操作员与口头指令对齐的锚点，从 1 开始。 */}
                <span className="ai-confirm-index">{index + 1}</span>
                <span className="ai-confirm-tool mono">{item.tool || "工具"}</span>
                {item.target ? <span className="ai-confirm-target">目标：{item.target}</span> : null}
              </div>
              <p className="ai-confirm-text">{item.summary}</p>
              {/* 参数可能为 null：此时只给文字摘要，不画空代码块。 */}
              {item.args === undefined || item.args === null ? null : (
                <pre className="ai-confirm-args">{formatArgs(item.args)}</pre>
              )}
            </div>
          ))}
        </div>
      ) : null}
    </>
  );
}
