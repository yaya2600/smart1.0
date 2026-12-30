// 会话卡片视图的媒体取数：优先最新屏幕截图（loot kind=screenshot），
// Linux 没有屏幕截图时退化为最近一次 shell 输出预览；都没有时由卡片显示图标占位。
// 截图字节按需读取并转成 blob URL，卸载或切回列表视图时统一释放，避免位图滞留内存。
import { useEffect, useRef, useState } from "react";
import { fetchAgentOutput } from "../../lib/agentApi";
import type { AgentOutputEntry } from "../../lib/agentTypes";
import { lootGetBytes, lootList } from "../../lib/commands";
import { imageMimeFromBytes, type LootListItem } from "../../lib/screenSnapshot";
import type { SessionRecord } from "../../lib/sessionTypes";

/** shell 预览最多展示的行数与单行字符上限：卡片是 16:9 缩略图，不宜塞入长文本。 */
const SHELL_PREVIEW_LINES = 4;
const SHELL_PREVIEW_CHARS = 64;
/** 取最近若干条终端记录生成预览，避免一次遍历整份历史输出。 */
const SHELL_SOURCE_ENTRIES = 8;

/** 卡片媒体数据：截图 blob URL 与 shell 文本行（均为按 agent id 索引）。 */
export interface OverviewThumbnails {
  /** agent id -> 最新截图 blob URL */
  screenshots: Record<string, string>;
  /** agent id -> shell 预览行（仅 Linux 无截图时生成） */
  shellLines: Record<string, string[]>;
}

/** 判断会话是否属于无图形桌面截图的 Linux 目标。 */
function isLinuxSession(session: SessionRecord): boolean {
  return session.agent === "Phantom" || /linux|ubuntu/i.test(session.os);
}

/** 单行裁剪：折叠空白并限制长度，保持 shell 缩略图一行可读。 */
function clipLine(text: string, max = SHELL_PREVIEW_CHARS): string {
  const normalized = text.replace(/\s+/g, " ").trim();
  return normalized.length > max ? `${normalized.slice(0, max - 1)}…` : normalized;
}

/** 从 agent 输出条目提取 shell 预览：命令行以 $ 开头，输出保留末尾若干行。 */
export function buildShellPreview(entries: readonly AgentOutputEntry[]): string[] {
  const lines: string[] = [];
  for (const entry of entries.slice(-SHELL_SOURCE_ENTRIES)) {
    if (entry.command_line?.trim()) {
      lines.push(`$ ${clipLine(entry.command_line)}`);
    }
    const body = (entry.output || entry.message || "").trim();
    if (!body) continue;
    for (const raw of body.split(/\r?\n/)) {
      const line = clipLine(raw);
      if (line) lines.push(line);
      if (lines.length >= SHELL_PREVIEW_LINES * 2) break;
    }
  }
  return lines.slice(-SHELL_PREVIEW_LINES);
}

/** 拉取单个 agent 的媒体：先查最新截图，Linux 无截图再拉 shell 输出。 */
async function loadAgentMedia(
  session: SessionRecord,
  isAlive: () => boolean,
  onScreenshot: (id: string, url: string) => void,
  onShell: (id: string, lines: string[]) => void,
): Promise<void> {
  let url: string | null = null;
  try {
    const page = await lootList<{ items?: LootListItem[] }>({
      kind: "screenshot",
      agentId: session.id,
      limit: 1,
    });
    const item = page.items?.[0];
    if (item) {
      const bytes = await lootGetBytes(item.id);
      url = URL.createObjectURL(new Blob([bytes], { type: imageMimeFromBytes(bytes) }));
    }
  } catch {
    // 无截图或读取失败都走后续兜底，不阻塞卡片渲染
  }
  if (!isAlive()) {
    if (url) URL.revokeObjectURL(url);
    return;
  }
  if (url) {
    onScreenshot(session.id, url);
    return;
  }
  if (!isLinuxSession(session)) return;
  try {
    const page = await fetchAgentOutput(session.id);
    const lines = buildShellPreview(page.entries);
    if (isAlive() && lines.length > 0) onShell(session.id, lines);
  } catch {
    // shell 历史不可读时保持图标占位
  }
}

/**
 * 为卡片视图中的 Agent 会话准备缩略媒体。
 * @param agents 当前页可见的 Agent 会话
 * @param enabled 仅在卡片视图开启时取数
 */
export function useOverviewThumbnails(agents: readonly SessionRecord[], enabled: boolean): OverviewThumbnails {
  const [screenshots, setScreenshots] = useState<Record<string, string>>({});
  const [shellLines, setShellLines] = useState<Record<string, string[]>>({});
  const aliveRef = useRef(true);
  const requestedRef = useRef(new Set<string>());
  const urlsRef = useRef<string[]>([]);
  const agentsRef = useRef(agents);
  agentsRef.current = agents;
  const idsKey = agents.map((agent) => agent.id).join(",");

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      for (const url of urlsRef.current) URL.revokeObjectURL(url);
      urlsRef.current = [];
    };
  }, []);

  useEffect(() => {
    if (!enabled) return;
    for (const session of agentsRef.current) {
      if (requestedRef.current.has(session.id)) continue;
      requestedRef.current.add(session.id);
      void loadAgentMedia(
        session,
        () => aliveRef.current,
        (id, url) => {
          urlsRef.current.push(url);
          setScreenshots((prev) => ({ ...prev, [id]: url }));
        },
        (id, lines) => setShellLines((prev) => ({ ...prev, [id]: lines })),
      );
    }
    // idsKey 变化才新增请求；requestedRef 保证同一 agent 只拉一次
  }, [enabled, idsKey]);

  return { screenshots, shellLines };
}
