//! AI 上下文来源的共享定义：类别、中文名、已选条目形状与事件值守卫。
//!
//! 面板顶部原先有一条常驻的「上下文来源」条，四个「未选择」占位长期占着
//! 第一屏却几乎不携带信息；选中结果现在只在输入框上方按需出现，
//! 所以那条界面已去掉，但类别与事件协议保留：其他页面仍通过
//! `smartlink:ai-context` 上报选中对象，label 为空串表示清除该来源。
//!
//! `log` 仍留在枚举里只为兼容既有事件形状，接收端已经忽略：日志条目只带一个文件名，
//! 既没有路径也没有内容，AI 侧也没有直接读日志文件的工具，挂在输入框上方只会误导用户。

/** 上下文来源枚举；也是事件 detail.kind 的合法取值。 */
export const AI_CONTEXT_KINDS = ["session", "file", "log", "knowledge", "remote"] as const;

/** 单个来源的判别值。 */
export type AiContextKind = (typeof AI_CONTEXT_KINDS)[number];

/** 五个来源的中文名；输入框上方的已选上下文带复用这份文案。 */
export const AI_CONTEXT_KIND_LABELS: Record<AiContextKind, string> = {
  session: "当前会话",
  file: "选中文件",
  log: "选中日志",
  knowledge: "最近知识条目",
  remote: "当前远程目标",
};

/** 一条已选中的上下文；随后续指令一起送给 AI 运行层。 */
export interface AttachedContextItem {
  /** 来源类别；同一类别只保留一条。 */
  kind: AiContextKind;
  /** 界面展示文本，例如文件名、日志行号或目标名；空串表示清除该 kind，不会生成空 chip。 */
  label: string;
  /** 来源方附带的原始数据；原样透传给运行层，当前不做结构化解析。 */
  payload?: unknown;
}

/** 判断任意值是否为合法来源，供 window 事件做 type guard。 */
export function isAiContextKind(value: unknown): value is AiContextKind {
  return typeof value === "string" && (AI_CONTEXT_KINDS as readonly string[]).includes(value);
}
