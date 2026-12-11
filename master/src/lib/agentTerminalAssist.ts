/**
 * Agent 交互终端辅助纯逻辑（WP-4.1）：
 * 按 Agent 家族提供命令补全词典、历史记录去重/模糊搜索、长输出折叠与「发给 AI」载荷组装。
 */

/** 单条命令补全建议。 */
export interface AgentCommandSuggestion {
  /** 建议命令文本。 */
  command: string;
  /** 中文简短说明。 */
  description: string;
  /** 来源：历史命令或内置词典。 */
  source: "history" | "builtin";
}

/** 超过该行数时单条回显支持一键折叠。 */
export const OUTPUT_COLLAPSE_LINE_THRESHOLD = 12;
/** 折叠态保留展示的前置行数。 */
export const OUTPUT_COLLAPSE_PREVIEW_LINES = 6;
/** 「发给 AI」单次附加的最大字符数，防止意外把几百 KB 原始输出塞爆提示词。 */
const MAX_AI_SNIPPET_CHARS = 8000;

interface CommandCatalogEntry {
  command: string;
  description: string;
  os: "windows" | "linux" | "both";
}

const COMMAND_CATALOG: readonly CommandCatalogEntry[] = [
  // 跨平台 / 通用
  { command: "screenshot", description: "截取当前桌面画面", os: "both" },
  { command: "whoami", description: "查看当前运行身份", os: "both" },
  // Windows（Demon / Archon / Specter）
  { command: "whoami /all", description: "查看当前用户、组与特权列表", os: "windows" },
  { command: "ipconfig /all", description: "查看网卡与 DNS 配置", os: "windows" },
  { command: "systeminfo", description: "查看主机系统与补丁详情", os: "windows" },
  { command: "tasklist /v", description: "列出进程及窗口标题", os: "windows" },
  { command: "netstat -ano", description: "查看监听端口与网络连接", os: "windows" },
  { command: "net user", description: "列出本机用户账号", os: "windows" },
  { command: "net localgroup administrators", description: "查看本机管理员组成员", os: "windows" },
  { command: "dir", description: "列出当前目录内容", os: "windows" },
  { command: "cd", description: "显示当前工作目录", os: "windows" },
  { command: "arp -a", description: "查看 ARP 邻接表", os: "windows" },
  { command: "route print", description: "查看路由表", os: "windows" },
  { command: "nltest /dclist:", description: "查询域控制器列表", os: "windows" },
  { command: "powershell -c ", description: "执行单条 PowerShell 表达式", os: "windows" },
  // Linux（Phantom）
  { command: "id", description: "查看当前 UID/GID 与所属组", os: "linux" },
  { command: "uname -a", description: "查看内核版本与架构", os: "linux" },
  { command: "ip addr", description: "查看网卡与 IP 地址", os: "linux" },
  { command: "ss -tulpn", description: "查看监听端口与关联进程", os: "linux" },
  { command: "ps aux", description: "查看系统全部进程", os: "linux" },
  { command: "ls -la", description: "列出当前目录详细文件", os: "linux" },
  { command: "pwd", description: "显示当前工作目录", os: "linux" },
  { command: "env", description: "查看当前环境变量", os: "linux" },
  { command: "cat /etc/os-release", description: "查看 Linux 发行版信息", os: "linux" },
  { command: "crontab -l", description: "查看当前用户定时任务", os: "linux" },
];

/** 按 Agent 家族与 OS 文本判定目标平台，决定补全词典倾向。 */
export function detectAgentPlatform(agentFamily?: string, osText?: string): "windows" | "linux" {
  const family = (agentFamily ?? "").toLowerCase();
  const os = (osText ?? "").toLowerCase();
  if (family.includes("phantom") || os.includes("linux") || os.includes("ubuntu") || os.includes("debian") || os.includes("centos")) {
    return "linux";
  }
  return "windows";
}

/** 写入命令历史：去重后置顶并截断到上限。 */
export function pushTerminalHistory(
  prev: readonly string[],
  command: string,
  limit = 50,
): string[] {
  const trimmed = command.trim();
  if (!trimmed) return [...prev];
  const deduped = prev.filter((item) => item !== trimmed);
  return [trimmed, ...deduped].slice(0, Math.max(1, limit));
}

/**
 * 合并历史命令与内置词典给出自动补全候选。
 * 前缀命中排在子串命中之前，历史命令排在同级内置词典之前。
 */
export function suggestAgentCommands(
  input: string,
  platform: "windows" | "linux",
  history: readonly string[],
  limit = 8,
): AgentCommandSuggestion[] {
  const needle = input.trim().toLowerCase();
  if (needle.length === 0) return [];

  const prefixHits: AgentCommandSuggestion[] = [];
  const subHits: AgentCommandSuggestion[] = [];
  const seen = new Set<string>();

  for (const cmd of history) {
    const low = cmd.toLowerCase();
    if (low === needle || seen.has(low)) continue;
    if (low.startsWith(needle)) {
      seen.add(low);
      prefixHits.push({ command: cmd, description: "历史命令", source: "history" });
    } else if (low.includes(needle)) {
      seen.add(low);
      subHits.push({ command: cmd, description: "历史命令", source: "history" });
    }
  }

  for (const item of COMMAND_CATALOG) {
    if (item.os !== "both" && item.os !== platform) continue;
    const low = item.command.toLowerCase();
    if (low === needle || seen.has(low)) continue;
    if (low.startsWith(needle)) {
      seen.add(low);
      prefixHits.push({ command: item.command, description: item.description, source: "builtin" });
    } else if (low.includes(needle) || item.description.toLowerCase().includes(needle)) {
      seen.add(low);
      subHits.push({ command: item.command, description: item.description, source: "builtin" });
    }
  }

  return [...prefixHits, ...subHits].slice(0, limit);
}

/** Ctrl+R 历史模糊搜索：支持空格分词多关键字与子序列匹配。 */
export function fuzzySearchHistory(
  history: readonly string[],
  query: string,
  limit = 10,
): string[] {
  const terms = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  if (terms.length === 0) return history.slice(0, limit);
  return history
    .filter((entry) => {
      const low = entry.toLowerCase();
      return terms.every((term) => low.includes(term));
    })
    .slice(0, limit);
}

/** 判断单条输出是否需要折叠按钮。 */
export function shouldCollapseOutput(text: string): boolean {
  return text.split("\n").length > OUTPUT_COLLAPSE_LINE_THRESHOLD;
}

/** 构造折叠预览文本及隐藏行数。 */
export function collapseOutputPreview(text: string): { preview: string; hiddenLines: number } {
  const lines = text.split("\n");
  if (lines.length <= OUTPUT_COLLAPSE_LINE_THRESHOLD) {
    return { preview: text, hiddenLines: 0 };
  }
  const shown = lines.slice(0, OUTPUT_COLLAPSE_PREVIEW_LINES).join("\n");
  return { preview: shown, hiddenLines: lines.length - OUTPUT_COLLAPSE_PREVIEW_LINES };
}

/** 构造「发给 AI 分析」的上下文事件载荷。 */
export function buildTerminalAiContextDetail(
  agentId: string,
  text: string,
  commandLine?: string | null,
): { kind: "log"; label: string; payload: { agentId: string; commandLine: string; text: string } } {
  const clipped =
    text.length > MAX_AI_SNIPPET_CHARS
      ? `${text.slice(0, MAX_AI_SNIPPET_CHARS)}\n…（已截断，原长 ${text.length} 字符）`
      : text;
  const cmd = commandLine?.trim() ?? "";
  const label = cmd ? `终端输出 ${cmd} (${agentId})` : `终端输出 (${agentId})`;
  return {
    kind: "log",
    label,
    payload: { agentId, commandLine: cmd, text: clipped },
  };
}
