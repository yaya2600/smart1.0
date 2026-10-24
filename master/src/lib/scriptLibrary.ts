// 脚本仓库的本地数据层。
//
// 为什么存在本机：teamserver 目前没有任何脚本相关 REST 接口
// （docs/AI-OPERATOR-PLAN.md 明确不做通用 Python 执行），
// 所以脚本正文与目录只能保存在浏览器侧 localStorage。
// 页面必须显式标注「保存在本机」，不能让人误以为脚本已同步到服务端。
//
// 下发执行则走真实链路：taskAgent → teamserver → agent，不经过本模块。
import type { SessionRecord } from "./sessionTypes";

/** 脚本语言；当前只支持 Windows agent，因为 taskAgent 固定包装 cmd.exe。 */
export type ScriptLanguage = "powershell" | "cmd";

/** 一条本地脚本记录。 */
export interface ScriptRecord {
  /** 本地唯一 id（创建时生成） */
  id: string;
  /** 展示名称 */
  name: string;
  /** 一句话说明 */
  description: string;
  /** 脚本语言 */
  language: ScriptLanguage;
  /** 脚本正文（多行） */
  content: string;
  /** 创建时间（ISO 8601） */
  createdAt: string;
  /** 最近修改时间（ISO 8601） */
  updatedAt: string;
}

/** localStorage 键名。 */
export const SCRIPT_STORAGE_KEY = "smartc2.scripts";

/** 脚本库变更事件名：同一窗口内的页面与侧栏徽章靠它同步。 */
export const SCRIPT_CHANGED_EVENT = "smartc2:scripts-changed";

/** 新建脚本时的输入。 */
export interface ScriptDraft {
  /** 展示名称 */
  name: string;
  /** 一句话说明 */
  description: string;
  /** 脚本语言 */
  language: ScriptLanguage;
  /** 脚本正文 */
  content: string;
}

/** PowerShell 启动参数：不加载 profile、非交互，适合无人值守执行。 */
const POWERSHELL_PREFIX = "powershell -NoProfile -NonInteractive -EncodedCommand";

/** CMD 多行语句的连接符。 */
const CMD_LINE_JOINER = " & ";

/**
 * 解析 localStorage 中的脚本文本。
 *
 * 任何一条记录结构不合法都会被丢弃，避免一条坏数据让整页崩溃。
 *
 * @param raw localStorage 原始字符串；null 表示从未保存过
 * @returns 合法脚本数组
 */
export function parseScripts(raw: string | null): ScriptRecord[] {
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(parsed)) return [];
  const result: ScriptRecord[] = [];
  for (const item of parsed) {
    if (typeof item !== "object" || item === null) continue;
    const record = item as Partial<ScriptRecord>;
    if (
      typeof record.id !== "string" ||
      typeof record.name !== "string" ||
      typeof record.content !== "string" ||
      (record.language !== "powershell" && record.language !== "cmd")
    ) {
      continue;
    }
    result.push({
      id: record.id,
      name: record.name,
      description: typeof record.description === "string" ? record.description : "",
      language: record.language,
      content: record.content,
      createdAt: typeof record.createdAt === "string" ? record.createdAt : "",
      updatedAt: typeof record.updatedAt === "string" ? record.updatedAt : "",
    });
  }
  return result;
}

/**
 * 从草稿生成一条完整记录。
 *
 * @param draft 表单输入；name/content 会去掉首尾空白
 * @param now 当前时间，默认取系统时间（测试可注入固定值）
 * @returns 带 id 与时间戳的记录
 */
export function createScript(draft: ScriptDraft, now: Date = new Date()): ScriptRecord {
  const stamp = now.toISOString();
  // id 只需在本机唯一：时间戳 + 随机后缀足够，避免引入 uuid 依赖
  const id = `script-${now.getTime()}-${Math.random().toString(36).slice(2, 8)}`;
  return {
    id,
    name: draft.name.trim(),
    description: draft.description.trim(),
    language: draft.language,
    content: draft.content.replace(/\r\n/g, "\n"),
    createdAt: stamp,
    updatedAt: stamp,
  };
}

/** 把字节串转 base64（浏览器与 node 均可用）。 */
function base64FromBinary(binary: string): string {
  return btoa(binary);
}

/**
 * 把脚本文本编码成 PowerShell -EncodedCommand 需要的 UTF-16LE base64。
 *
 * PowerShell 的 -EncodedCommand 只接受 UTF-16LE，直接传 UTF-8 base64
 * 会被解成乱码，这是该参数最常见的问题。
 *
 * @param text 脚本正文
 * @returns base64 文本
 */
export function encodePowerShellCommand(text: string): string {
  let binary = "";
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    binary += String.fromCharCode(code & 0xff, (code >> 8) & 0xff);
  }
  return base64FromBinary(binary);
}

/**
 * 把脚本翻译成 agent 可执行的命令行。
 *
 * taskAgent 会把整条命令交给 cmd.exe /c，因此：
 * - PowerShell：用 -EncodedCommand 传正文，避免引号与换行被 CMD 吞掉；
 * - CMD：逐行用 `&` 连接，空行忽略。
 *
 * @param script 脚本记录
 * @returns 可直接交给 taskAgent 的命令行
 */
export function buildExecutionCommand(script: Pick<ScriptRecord, "language" | "content">): string {
  if (script.language === "powershell") {
    return `${POWERSHELL_PREFIX} ${encodePowerShellCommand(script.content)}`;
  }
  const lines = script.content
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
  return lines.join(CMD_LINE_JOINER);
}
/** 从本机 localStorage 读取脚本库；存储不可用时返回空数组。 */
export function loadScripts(): ScriptRecord[] {
  try {
    return parseScripts(window.localStorage.getItem(SCRIPT_STORAGE_KEY));
  } catch {
    // 隐私模式或存储被禁用：按空仓库处理，不影响页面渲染
    return [];
  }
}

/** 写回本机 localStorage 并广播变更；写入失败时返回 false。 */
export function saveScripts(records: ScriptRecord[]): boolean {
  try {
    window.localStorage.setItem(SCRIPT_STORAGE_KEY, JSON.stringify(records));
    notifyScriptsChanged();
    return true;
  } catch {
    return false;
  }
}

/** 广播脚本库变更事件，让侧栏徽章与其它页面同步刷新。 */
export function notifyScriptsChanged(): void {
  try {
    window.dispatchEvent(new Event(SCRIPT_CHANGED_EVENT));
  } catch {
    // 非浏览器环境（单测）没有 window：静默跳过
  }
}

/**
 * 判断会话是否可执行本页脚本。
 *
 * taskAgent 走 Demon 的 CommandProc，命令固定由 cmd.exe /c 包装，
 * 因此只有 Windows 家族（Demon / Archon / Specter）可执行；
 * Phantom 是 Linux agent，禁用下发并在界面说明原因。
 */
export function isWindowsSession(session: Pick<SessionRecord, "agent" | "os">): boolean {
  if (session.agent === "Phantom") return false;
  return !/linux|ubuntu|debian|centos|red hat/i.test(session.os);
}
/** Windows 单条命令行长度上限：cmd.exe 实际约 8191 字符，留 191 字符安全余量。 */
export const MAX_EXECUTION_COMMAND_CHARS = 8000;

/**
 * 检查编码后的命令行是否超出 Windows 上限。
 *
 * PowerShell 走 -EncodedCommand 后长度约为正文的 2.67 倍，
 * 长脚本会在 agent 侧被截断或直接报错；提前拦截并给出可执行建议。
 *
 * @param command buildExecutionCommand 的结果
 * @returns 超限时的中文说明；未超限返回 null
 */
export function executionCommandError(command: string): string | null {
  if (command.length <= MAX_EXECUTION_COMMAND_CHARS) return null;
  return `脚本编码后为 ${command.length} 字符，超过 Windows 命令行上限 ${MAX_EXECUTION_COMMAND_CHARS} 字符；请拆分为多个脚本或缩短正文。`;
}