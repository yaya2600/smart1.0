//! 输入框的斜杠命令：定义、匹配与「当前是否在输入命令」的判定。
//!
//! 命令只在草稿以 `/` 开头且尚未换行时生效，避免正文里的斜杠误触；
//! 这里不碰业务状态，执行动作留在 Composer，便于单独测试匹配逻辑。

/** 一条斜杠命令。 */
export interface ChatCommand {
  /** 稳定标识，执行分支按它分派。 */
  id: "new" | "retry" | "settings" | "stop" | "clear";
  /** `/` 后的匹配词，只允许小写字母。 */
  keyword: string;
  /** 列表主文案。 */
  label: string;
  /** 一行说明，讲清执行后发生什么。 */
  hint: string;
}

/** 全部命令；顺序即列表顺序。 */
export const CHAT_COMMANDS: readonly ChatCommand[] = [
  { id: "new", keyword: "new", label: "新会话", hint: "保留当前会话，另起一条空白对话" },
  { id: "retry", keyword: "retry", label: "重试上一条", hint: "用同一指令再跑一遍最后一条轮次" },
  { id: "settings", keyword: "settings", label: "模型设置", hint: "打开设置里的模型页签" },
  { id: "stop", keyword: "stop", label: "停止当前", hint: "终止正在执行的轮次" },
  { id: "clear", keyword: "clear", label: "清空输入", hint: "只清空草稿，不影响会话内容" },
] as const;

/** 命令词最大长度；超过就当作普通文本，避免每敲一句都以斜杠开头被拦。 */
const COMMAND_QUERY_MAX_CHARS = 16;

/**
 * 从草稿里取出待匹配的命令词；不在命令态时返回 null。
 *
 * 只接受单行、无空格的 `/xxx` 形态：带参数的斜杠命令留到以后再加，
 * 现在提前放行会让用户以为参数生效，实际被忽略。
 */
export function commandQuery(input: string): string | null {
  if (!input.startsWith("/") || input.includes("\n")) return null;
  const rest = input.slice(1).trim();
  if (rest.length === 0) return "";
  if (rest.length > COMMAND_QUERY_MAX_CHARS || /\s/.test(rest)) return null;
  return rest.toLowerCase();
}

/** 按前缀优先、包含其次的顺序过滤命令；空查询返回全部。 */
export function matchCommands(query: string): ChatCommand[] {
  if (query.length === 0) return [...CHAT_COMMANDS];
  const prefix = CHAT_COMMANDS.filter((command) => command.keyword.startsWith(query));
  const inside = CHAT_COMMANDS.filter(
    (command) => !command.keyword.startsWith(query) && command.keyword.includes(query),
  );
  return [...prefix, ...inside];
}
