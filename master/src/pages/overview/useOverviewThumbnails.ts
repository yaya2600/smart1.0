// 会话卡片视图的媒体取数：优先最新屏幕截图（loot kind=screenshot）；
// 没有截图时对在线的 Windows/图形 agent 主动下发 2510 截图并等待 loot 落库再显示，
// 截图会随 loot 持久化，下次进入卡片视图直接复用；
// Linux/Phantom 没有图形截图，退化为最近 shell 输出预览；都没有时由卡片显示图标占位。
// 自动更新：卡片视图每 300 秒刷新一次缩略图（在线 agent 重新请求 2510，远程目标重读上次连接保存的图）。
import { useEffect, useRef, useState } from "react";
import { fetchAgentOutput, taskAgent } from "../../lib/agentApi";
import type { AgentOutputEntry } from "../../lib/agentTypes";
import { lootGetBytes, lootList } from "../../lib/commands";
import {
  SNAPSHOT_POLL_INTERVAL_MS,
  imageMimeFromBytes,
  pickNewestNewLoot,
  type LootListItem,
} from "../../lib/screenSnapshot";
import type { SessionRecord } from "../../lib/sessionTypes";
import type { RemoteTarget } from "../../lib/remoteApi";
import { REMOTE_THUMB_REFRESH_MS, loadRemoteThumbnail, remoteThumbKey } from "../../lib/remoteThumbnails";

/** shell 预览最多展示的行数与单行字符上限：卡片是 16:9 缩略图，不宜塞入长文本。 */
const SHELL_PREVIEW_LINES = 4;
const SHELL_PREVIEW_CHARS = 64;
/** 取最近若干条终端记录生成预览，避免一次遍历整份历史输出。 */
const SHELL_SOURCE_ENTRIES = 8;
/** 卡片截图等待上限：比屏幕页的 60 秒短，超时后回退图标，不长期占住并发槽位。 */
const CARD_CAPTURE_TIMEOUT_MS = 20_000;
/** 同时进行的截图/媒体加载上限：避免进入卡片视图时瞬间向全部 agent 下 2510。 */
const MAX_CONCURRENT_LOADS = 3;

/** 卡片媒体数据：截图 blob URL 与 shell 文本行（均为按 agent id 索引）。 */
export interface OverviewThumbnails {
  /** agent id -> 最新截图 blob URL */
  screenshots: Record<string, string>;
  /** agent id -> shell 预览行（仅 Linux 无截图时生成） */
  shellLines: Record<string, string[]>;
  /** remote thumb key -> 上次连接保存的缩略图 data URL */
  remoteScreenshots: Record<string, string>;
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

/** 轮询间隔等待；可被取消检查打断的简单封装。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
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

/** 读取某 agent 最新一条截图并转成 blob URL；没有截图或失败返回 null。 */
async function loadLatestScreenshot(agentId: string): Promise<string | null> {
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

/**
 * 主动请求一张新截图：先记下当前最新 loot id 作为基线，下发 2510 后轮询 loot，
 * 只能接受比基线更新的记录。成功后 loot 已持久化，下次卡片可直接读到。
 */
async function requestFreshScreenshot(session: SessionRecord, isAlive: () => boolean): Promise<string | null> {
  if (session.status !== "active") return null;
  let baselineId = 0;
  try {
    const page = await lootList<{ items?: LootListItem[] }>({
      kind: "screenshot",
      agentId: session.id,
      limit: 1,
    });
    baselineId = page.items?.[0]?.id ?? 0;
  } catch {
    baselineId = 0;
  }
  try {
    await taskAgent(session.id, "screenshot", "screenshot");
  } catch {
    return null;
  }
  const deadline = Date.now() + CARD_CAPTURE_TIMEOUT_MS;
  while (Date.now() < deadline && isAlive()) {
    await sleep(SNAPSHOT_POLL_INTERVAL_MS);
    if (!isAlive()) return null;
    try {
      const page = await lootList<{ items?: LootListItem[] }>({
        kind: "screenshot",
        agentId: session.id,
        limit: 1,
      });
      const fresh = pickNewestNewLoot(page.items ?? [], baselineId);
      if (!fresh) continue;
      const bytes = await lootGetBytes(fresh.id);
      return URL.createObjectURL(new Blob([bytes], { type: imageMimeFromBytes(bytes) }));
    } catch {
      // 单次轮询失败继续等待下一次
    }
  }
  return null;
}

/** 拉取单个 agent 的媒体：优先最新截图，没有或强制刷新时请求新截图；Linux 回退 shell 输出。 */
async function loadAgentMedia(
  session: SessionRecord,
  isAlive: () => boolean,
  forceFresh: boolean,
  onScreenshot: (id: string, url: string) => void,
  onShell: (id: string, lines: string[]) => void,
): Promise<void> {
  let url: string | null = forceFresh ? null : await loadLatestScreenshot(session.id);
  if (!isAlive()) {
    if (url) URL.revokeObjectURL(url);
    return;
  }
  if (!url && !isLinuxSession(session)) {
    url = await requestFreshScreenshot(session, isAlive);
    // 强制刷新失败（休眠/超时）时回退已有截图，避免把卡片打回图标
    if (!url && forceFresh) url = await loadLatestScreenshot(session.id);
    if (!isAlive()) {
      if (url) URL.revokeObjectURL(url);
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
 * @param enabled 仅在卡片视图开启时取数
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
  const [tick, setTick] = useState(0);
  // 每次挂载/清理递增代号：卸载后仍在途的请求完成后丢弃结果并释放 URL。
  const generationRef = useRef(0);
  const requestedRef = useRef(new Set<string>());
  const requestedRemoteRef = useRef(new Set<string>());
  const inFlightRemoteRef = useRef(new Set<string>());
  const urlsRef = useRef<Record<string, string>>({});
  const agentsRef = useRef(agents);
  agentsRef.current = agents;
  const targetsRef = useRef(targets);
  targetsRef.current = targets;
  const lastAgentSignalRef = useRef({ tick: -1, refreshToken });
  const lastRemoteSignalRef = useRef({ tick: -1, refreshToken });
  const idsKey = agents.map((agent) => agent.id).join(",");
  const targetsKey = targets.map((target) => remoteThumbKey(target.protocol, target.host, target.port)).join(",");

  useEffect(() => {
    const gen = ++generationRef.current;
    return () => {
      if (generationRef.current === gen) generationRef.current += 1;
      for (const url of Object.values(urlsRef.current)) URL.revokeObjectURL(url);
      urlsRef.current = {};
      requestedRef.current.clear();
      requestedRemoteRef.current.clear();
      inFlightRemoteRef.current.clear();
    };
  }, []);

  // 每 300 秒触发一次自动刷新。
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
    for (const session of agentsRef.current) {
      if (requestedRef.current.has(session.id)) continue;
      requestedRef.current.add(session.id);
      void (async () => {
        await acquireLoadSlot();
        try {
          if (!isAlive()) return;
          await loadAgentMedia(
            session,
            isAlive,
            forceRefresh,
            (id, url) => {
              const previous = urlsRef.current[id];
              if (previous && previous !== url) URL.revokeObjectURL(previous);
              urlsRef.current[id] = url;
              setScreenshots((prev) => ({ ...prev, [id]: url }));
            },
            (id, lines) => setShellLines((prev) => ({ ...prev, [id]: lines })),
          );
        } finally {
          releaseLoadSlot();
        }
      })();
    }
    // idsKey 变化只补新 agent；tick / refreshToken 变化触发全量刷新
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
    // 刚关闭工作台时缩略图可能还在写库，1.5 秒后补拉一次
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

  return { screenshots, shellLines, remoteScreenshots };
}
