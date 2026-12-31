// 会话卡片视图的媒体取数：
// - Agent 优先读取 `ts_settings["remote.thumb.agent://<id>"]`（由后端 2510 压缩落库，不污染 loot）；
// - 若尚未生成过缩略图，回退兼容旧 loot 最新截图；仍无图时对在线图形 Agent 主动下发 `__card_thumbnail__` 2510；
// - Linux/Phantom 无图形截图时回退最近 shell 输出预览；
// - 卡片视图处于可见态时每 300 秒刷新一次；并暴露 `loadingIds` 供卡片渲染骨架态。
import { useEffect, useRef, useState } from "react";
import { fetchAgentOutput } from "../../lib/agentApi";
import type { AgentOutputEntry } from "../../lib/agentTypes";
import { lootGetBytes, lootList } from "../../lib/commands";
import { imageMimeFromBytes, type LootListItem } from "../../lib/screenSnapshot";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget } from "../../lib/remoteApi";
import {
  REMOTE_THUMB_REFRESH_MS,
  agentThumbKey,
  loadRemoteThumbnail,
  remoteThumbKey,
} from "../../lib/remoteThumbnails";
import { captureAgentCardThumbnail } from "../../lib/agentScreenshots";

/** shell 预览最多展示的行数与单行字符上限：卡片是 16:9 缩略图，不宜塞入长文本。 */
const SHELL_PREVIEW_LINES = 4;
const SHELL_PREVIEW_CHARS = 64;
/** 取最近若干条终端记录生成预览，避免一次遍历整份历史输出。 */
const SHELL_SOURCE_ENTRIES = 8;
/** 同时进行的截图/媒体加载上限：避免进入卡片视图时瞬间向全部 agent 下 2510。 */
const MAX_CONCURRENT_LOADS = 3;

/** 卡片媒体数据：截图 URL、shell 预览行、远程目标截图与正在抓取的 agent 集合。 */
export interface OverviewThumbnails {
  /** agent id -> 最新缩略图 data URL 或 blob URL */
  screenshots: Record<string, string>;
  /** agent id -> shell 预览行（仅 Linux 无截图时生成） */
  shellLines: Record<string, string[]>;
  /** remote thumb key -> 上次连接保存的缩略图 data URL */
  remoteScreenshots: Record<string, string>;
  /** 正在向在线 Agent 抓取画面的 id 集合（用于展示加载骨架） */
  loadingIds: ReadonlySet<string>;
}

/** 进程内并发信号量：限制卡片截图/输出读取的并行数。 */
let activeLoads = 0;
const waitingLoads: Array<() => void> = [];

/** 获取一个加载槽位；槽位满时排队等待。 */
function acquireLoadSlot(): Promise<void> {
  if (activeLoads < MAX_CONCURRENT_LOADS) {
    activeLoads += 1;
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    waitingLoads.push(() => {
      activeLoads += 1;
      resolve();
    });
  });
}

/** 释放加载槽位，并唤醒队首等待者。 */
function releaseLoadSlot(): void {
  activeLoads = Math.max(0, activeLoads - 1);
  const next = waitingLoads.shift();
  if (next) next();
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

/** 兼容旧会话：读取某 agent 最新一条 loot 截图并转成 blob URL。 */
async function loadLegacyLootScreenshot(agentId: string): Promise<string | null> {
  try {
    const page = await lootList<{ items?: LootListItem[] }>({
      kind: "screenshot",
      agentId,
      limit: 1,
    });
    const item = page.items?.[0];
    if (!item) return null;
    const bytes = await lootGetBytes(item.id);
    return URL.createObjectURL(new Blob([bytes], { type: imageMimeFromBytes(bytes) }));
  } catch {
    return null;
  }
}

/** 读取持久化缩略图：优先 ts_settings 缩略图，缺失时兼容旧 loot。 */
async function loadCachedScreenshot(agentId: string): Promise<string | null> {
  const cached = await loadRemoteThumbnail(agentThumbKey(agentId));
  if (cached) return cached;
  return loadLegacyLootScreenshot(agentId);
}

/** 拉取单个 agent 的媒体：优先持久化缩略图，缺失或定时刷新时走 `__card_thumbnail__` 2510。 */
async function loadAgentMedia(
  session: SessionRecord,
  isAlive: () => boolean,
  forceFresh: boolean,
  onLoadingChange: (id: string, loading: boolean) => void,
  onScreenshot: (id: string, url: string) => void,
  onShell: (id: string, lines: string[]) => void,
): Promise<void> {
  let url: string | null = forceFresh ? null : await loadCachedScreenshot(session.id);
  if (!isAlive()) {
    if (url?.startsWith("blob:")) URL.revokeObjectURL(url);
    return;
  }
  if (!url && !isLinuxSession(session) && session.status === "active") {
    onLoadingChange(session.id, true);
    try {
      url = await captureAgentCardThumbnail(session.id);
    } finally {
      onLoadingChange(session.id, false);
    }
    // 强制刷新失败（休眠/超时）时回退已有缩略图，避免把卡片打回图标
    if (!url && forceFresh) url = await loadCachedScreenshot(session.id);
    if (!isAlive()) {
      if (url?.startsWith("blob:")) URL.revokeObjectURL(url);
      return;
    }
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
 * 为卡片视图中的 Agent 会话与远程目标准备缩略媒体。
 * @param agents 当前页可见的 Agent 会话
 * @param targets 当前页可见的 SSH / RDP 远程目标
 * @param enabled 仅在卡片视图开启且未被工作台覆盖时取数
 * @param refreshToken 外部刷新信号（例如工作台关闭回到卡片页时变化）
 */
export function useOverviewThumbnails(
  agents: readonly SessionRecord[],
  targets: readonly RemoteTarget[],
  enabled: boolean,
  refreshToken: string | number = 0,
): OverviewThumbnails {
  const [screenshots, setScreenshots] = useState<Record<string, string>>({});
  const [shellLines, setShellLines] = useState<Record<string, string[]>>({});
  const [remoteScreenshots, setRemoteScreenshots] = useState<Record<string, string>>({});
  const [loadingIds, setLoadingIds] = useState<Set<string>>(() => new Set());
  const [tick, setTick] = useState(0);
  const generationRef = useRef(0);
  // agent id -> 上次发起加载时的状态签名：状态变化（如休眠→在线）时允许重新抓图。
  const requestedRef = useRef(new Map<string, string>());
  const requestedRemoteRef = useRef(new Set<string>());
  const inFlightRemoteRef = useRef(new Set<string>());
  const blobUrlsRef = useRef<Record<string, string>>({});
  const agentsRef = useRef(agents);
  agentsRef.current = agents;
  const targetsRef = useRef(targets);
  targetsRef.current = targets;
  const lastAgentSignalRef = useRef({ tick: -1, refreshToken });
  const lastRemoteSignalRef = useRef({ tick: -1, refreshToken });
  // 状态纳入依赖：Agent 从休眠→在线时触发一次补抓，而不是等下一轮 300 秒定时器。
  const idsKey = agents.map((agent) => `${agent.id}:${agent.status}`).join(",");
  const targetsKey = targets.map((target) => remoteThumbKey(target.protocol, target.host, target.port)).join(",");

  useEffect(() => {
    const gen = ++generationRef.current;
    return () => {
      if (generationRef.current === gen) generationRef.current += 1;
      for (const url of Object.values(blobUrlsRef.current)) URL.revokeObjectURL(url);
      blobUrlsRef.current = {};
      requestedRef.current.clear();
      requestedRemoteRef.current.clear();
      inFlightRemoteRef.current.clear();
    };
  }, []);

  // 每 300 秒触发一次自动刷新（仅在卡片视图可见时激活）。
  useEffect(() => {
    if (!enabled) return;
    const timer = setInterval(() => setTick((value) => value + 1), REMOTE_THUMB_REFRESH_MS);
    return () => clearInterval(timer);
  }, [enabled]);

  useEffect(() => {
    if (!enabled) return;
    const gen = generationRef.current;
    const isAlive = () => generationRef.current === gen;
    const last = lastAgentSignalRef.current;
    const forceRefresh = last.tick !== -1 && (last.tick !== tick || last.refreshToken !== refreshToken);
    lastAgentSignalRef.current = { tick, refreshToken };
    if (forceRefresh) requestedRef.current.clear();

    const setAgentLoading = (id: string, loading: boolean) => {
      if (!isAlive()) return;
      setLoadingIds((prev) => {
        if (loading && prev.has(id)) return prev;
        if (!loading && !prev.has(id)) return prev;
        const next = new Set(prev);
        if (loading) next.add(id);
        else next.delete(id);
        return next;
      });
    };

    for (const session of agentsRef.current) {
      const signature = session.status;
      if (requestedRef.current.get(session.id) === signature) continue;
      requestedRef.current.set(session.id, signature);
      void (async () => {
        await acquireLoadSlot();
        try {
          if (!isAlive()) return;
          await loadAgentMedia(
            session,
            isAlive,
            forceRefresh,
            setAgentLoading,
            (id, url) => {
              const previousBlob = blobUrlsRef.current[id];
              if (previousBlob && previousBlob !== url) {
                URL.revokeObjectURL(previousBlob);
                delete blobUrlsRef.current[id];
              }
              if (url.startsWith("blob:")) {
                blobUrlsRef.current[id] = url;
              }
              setScreenshots((prev) => (prev[id] === url ? prev : { ...prev, [id]: url }));
            },
            (id, lines) => setShellLines((prev) => ({ ...prev, [id]: lines })),
          );
        } finally {
          releaseLoadSlot();
        }
      })();
    }
  }, [enabled, idsKey, tick, refreshToken]);

  // 远程目标（SSH/RDP）读取上次连接保存的缩略图；没有时卡片回退图标。
  useEffect(() => {
    if (!enabled) return;
    const gen = generationRef.current;
    const isAlive = () => generationRef.current === gen;
    const last = lastRemoteSignalRef.current;
    const forceReload = last.tick !== -1 && (last.tick !== tick || last.refreshToken !== refreshToken);
    lastRemoteSignalRef.current = { tick, refreshToken };
    if (forceReload) requestedRemoteRef.current.clear();

    const loadAll = () => {
      for (const target of targetsRef.current) {
        const key = remoteThumbKey(target.protocol, target.host, target.port);
        if (requestedRemoteRef.current.has(key) || inFlightRemoteRef.current.has(key)) continue;
        inFlightRemoteRef.current.add(key);
        void loadRemoteThumbnail(key).then((url) => {
          inFlightRemoteRef.current.delete(key);
          if (!url || !isAlive()) return;
          requestedRemoteRef.current.add(key);
          setRemoteScreenshots((prev) => (prev[key] === url ? prev : { ...prev, [key]: url }));
        });
      }
    };
    loadAll();
    const retry = forceReload
      ? setTimeout(() => {
          requestedRemoteRef.current.clear();
          loadAll();
        }, 1_500)
      : undefined;
    return () => {
      if (retry !== undefined) clearTimeout(retry);
    };
  }, [enabled, targetsKey, tick, refreshToken]);

  return { screenshots, shellLines, remoteScreenshots, loadingIds };
}
