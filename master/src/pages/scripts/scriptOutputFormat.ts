// 脚本执行输出的纯格式化工具。
//
// 这里只做「把 agent_exec 的原始返回变成可渲染的行」这一件事：
// 不持有 React 状态、不访问 Tauri、不发请求，因此可以单独推演与复用。
// 拆出本文件的原因：useScriptRun 需要同时管请求竞态与视图状态，
// 再塞十来个纯函数会超过 300 行上限，也不利于定位问题。

/** 命令回显单行截断长度，单位字符：完整命令行可能接近 8000 字符。 */
export const COMMAND_ECHO_MAX_CHARS = 160;

/** 输出行类别：决定配色，与交互终端的 term-line 修饰类一一对应。 */
export type ScriptOutputKind = "out" | "error" | "exit" | "command";

/** 一条执行输出；时间戳在追加时生成，不使用服务端时间。 */
export interface ScriptOutputLine {
  /** 行唯一 id，仅用于 React key */
  id: string;
  /** 行类别 */
  kind: ScriptOutputKind;
  /** 展示文本 */
  text: string;
  /** 追加时刻，本地 HH:mm:ss */
  time: string;
}

/** 逐行递增序号，保证同一毫秒内生成的多行 id 也不重复。 */
let lineSequence = 0;

/** 数字补零到两位，供时钟文本使用。 */
function pad(value: number): string {
  return String(value).padStart(2, "0");
}

/** 生成 `HH:mm:ss` 本地时钟文本；接收 Date 便于测试注入。 */
export function clockNow(date: Date = new Date()): string {
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/**
 * 生成一行输出记录。
 *
 * @param kind 行类别
 * @param text 展示文本
 * @returns 带唯一 id 与本地时刻的记录
 */
export function makeLine(kind: ScriptOutputKind, text: string): ScriptOutputLine {
  lineSequence += 1;
  // Date.now 在同一毫秒可能重复，序号部分补足唯一性
  return {
    id: `script-line-${Date.now()}-${lineSequence}`,
    kind,
    text,
    time: clockNow(),
  };
}

/** 把任意抛出值收敛成一句可读文本；Error 用 message，其余直接字符串化。 */
export function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 把 unknown 形态的 output 归一成文本；数组按行拼接。 */
export function outputToText(value: unknown): string {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) {
    return value.map((item) => (typeof item === "string" ? item : String(item))).join("\n");
  }
  if (value === null || value === undefined) return "";
  return String(value);
}

/** 把 unknown 形态的 exit_code 归一成数字；拿不到或非有限数返回 null。 */
export function outputToExitCode(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  // Rust 侧可能把整数序列化成字符串，这里一并接受
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

/** 回显用命令文本：超长时截断并加省略号，避免撑破输出区宽度。 */
export function echoCommand(command: string): string {
  if (command.length <= COMMAND_ECHO_MAX_CHARS) return command;
  return `${command.slice(0, COMMAND_ECHO_MAX_CHARS)}…`;
}

/**
 * 把命令输出切成展示行。
 *
 * 统一换行符并按行拆分；空输出返回空数组，避免渲染出一行空白。
 * 正文末尾的空行会被去掉，中间空行保留，方便看清分段。
 */
export function outputLines(text: string): ScriptOutputLine[] {
  const normalized = text.replace(/\r\n/g, "\n").trimEnd();
  if (!normalized) return [];
  return normalized.split("\n").map((line) => makeLine("out", line));
}
