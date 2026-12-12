//! 文件上传 / 下载编排：命令下发、事件等待、进度与历史落库。
//!
//! 为什么集中成一个 hook：传输是「选中态 + 目标目录 + busy + 历史」的组合状态，
//! 拆散到多个组件会出现按钮禁用态与进度条不同步。视图层只拿最终字段渲染。
//!
//! 数据面全部走 v2 零 Base64 命令：上传把本地路径直接交给 `agent_upload_file`，
//! 下载在回执落 loot 后由 `loot_save_to_dir` 直接落盘，文件字节不经过 WebView。

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { localFsStat, lootList, lootSaveToDir } from "../../lib/commands.ts";
import { awaitTransferWith, describeTransferError, type TransferDirection } from "../../lib/fileTransfer.ts";
import { onAgentEvent } from "../../lib/events.ts";
import { useToast } from "../../components/ui/toast.tsx";
import { nextTransferId } from "./format.ts";
import { joinRemotePath } from "./remoteListing.ts";
import { findProgressRecord, toProgress, statSizeOf } from "./transferProgress.ts";
import { waitForLootForTask } from "./downloadLoot.ts";
import { useTransferHistory } from "./useTransferHistory.ts";
import { agentEventSource, agentTransport, extractTaskId } from "./transferTransport.ts";
import type { LocalEntry, RemoteEntry, TransferProgress } from "./types.ts";

/** 上传进度百分比满值：串行上传按「已完成文件数 / 总数」推进到该值。 */
const UPLOAD_PERCENT_FULL = 100;

/**
 * 按任务 id 反查 loot 时的单页条数。
 *
 * 一个会话通常只有个位数到几十条下载记录；50 条能覆盖最近的下载，
 * 同时避免把整张 loot 表拉进 WebView。
 */
const DOWNLOAD_LOOT_PAGE_LIMIT = 50;

/** `useFileTransfer` 的入参：两侧目录、选中项与刷新回调。 */
export interface FileTransferOptions {
  /** 目标会话 id；空串表示没有可用会话。 */
  agentId: string;
  /** 本地当前目录绝对路径；空串表示尚未读取成功。 */
  localDir: string;
  /** 远端当前目录绝对路径；空串表示尚未读取成功。 */
  remoteDir: string;
  /** 本地栏选中的文件（目录已剔除）。 */
  uploadEntries: LocalEntry[];
  /** 远端栏选中的文件（目录已剔除）。 */
  downloadEntries: RemoteEntry[];
  /** 远端目录是否正在加载：加载中禁用传输，避免落到旧目录。 */
  remoteLoading: boolean;
  /** 刷新远端目录；上传成功后调用。 */
  reloadRemote: (path?: string) => void;
  /** 刷新本地目录；下载成功后调用。 */
  reloadLocal: (path?: string) => void;
}

/** 传输编排对外暴露的状态与动作。 */
export interface FileTransferState {
  /** 当前进行的传输方向；空闲为 null。 */
  busy: TransferDirection | null;
  /** 上传按钮是否可用。 */
  canUpload: boolean;
  /** 下载按钮是否可用。 */
  canDownload: boolean;
  /** 上传百分比（0..100）；空闲时为 null。 */
  uploadPercent: number | null;
  /** 上传进度旁的文字说明。 */
  uploadLabel: string;
  /** 下载进度；没有事件时为 null。 */
  progress: TransferProgress | null;
  /** 开始串行上传指定文件（省略时使用当前选中的本地文件）。 */
  upload: (overrideEntries?: readonly LocalEntry[]) => Promise<void>;
  /** 开始串行下载指定文件（省略时使用当前选中的远端文件）。 */
  download: (overrideEntries?: readonly RemoteEntry[]) => Promise<void>;
  /** 历史区块状态。 */
  history: ReturnType<typeof useTransferHistory>["state"];
}

/** 文件传输 hook：串行执行，保证历史顺序与界面提示可预期。 */
export function useFileTransfer(options: FileTransferOptions): FileTransferState {
  const {
    agentId,
    localDir,
    remoteDir,
    uploadEntries,
    downloadEntries,
    remoteLoading,
    reloadRemote,
    reloadLocal,
  } = options;
  const toast = useToast();
  const { state: history, pushRecord } = useTransferHistory();

  const [busy, setBusy] = useState<TransferDirection | null>(null);
  const [uploadPercent, setUploadPercent] = useState<number | null>(null);
  const [uploadLabel, setUploadLabel] = useState("");
  const [progress, setProgress] = useState<TransferProgress | null>(null);

  /** 当前正在等待的下载任务 id；事件回调据此过滤无关进度。 */
  const activeTaskRef = useRef<string>("");

  // 下载进度只认事件推送：订阅一次，任务 id 不匹配的事件直接丢弃。
  useEffect(() => {
    let off: (() => void) | null = null;
    let cancelled = false;
    void onAgentEvent<unknown>((payload) => {
      if (cancelled) return;
      const taskId = activeTaskRef.current;
      if (!taskId) return;
      const record = findProgressRecord(payload, taskId, 0);
      if (record !== null) setProgress(toProgress(record));
    }).then((unlisten) => {
      if (cancelled) {
        unlisten();
        return;
      }
      off = unlisten;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, []);

  const target = useMemo(() => {
    if (!agentId || !localDir.trim() || !remoteDir.trim()) return null;
    return { agentId, localDir: localDir.trim(), remoteDir: remoteDir.trim() };
  }, [agentId, localDir, remoteDir]);

  const canUpload = Boolean(target && uploadEntries.length > 0 && busy === null && !remoteLoading);
  const canDownload = Boolean(target && downloadEntries.length > 0 && busy === null && !remoteLoading);

  /** 传输失败也要落历史：用户需要看到失败原因，而不是只弹一次 toast。 */
  const recordFailure = useCallback(
    (
      direction: TransferDirection,
      localPath: string,
      remotePath: string,
      sizeBytes: number | null,
      error: unknown,
    ) => {
      pushRecord({
        id: nextTransferId(),
        at: Date.now(),
        direction,
        localPath,
        remotePath,
        sizeBytes,
        status: "failed",
        error: describeTransferError(error),
        agentId: target?.agentId ?? agentId,
      });
    },
    [agentId, pushRecord, target],
  );

  /** 上传单个文件：取 stat → 把本地路径交给 Rust 直接读盘入队 → 等回执（零 Base64）。 */
  const uploadOne = useCallback(
    async (active: NonNullable<typeof target>, entry: LocalEntry): Promise<void> => {
      const stat = await localFsStat<unknown>(entry.path);
      const sizeBytes = statSizeOf(stat, entry.size);
      const remotePath = joinRemotePath(active.remoteDir, entry.name);
      const result = await agentTransport.upload({
        agentId: active.agentId,
        localPath: entry.path,
        remotePath,
      });
      const taskId = extractTaskId(result);
      if (taskId === null) throw new Error("上传命令没有返回任务 id，无法等待回执");
      await awaitTransferWith(agentEventSource, taskId, "upload");
      pushRecord({
        id: nextTransferId(),
        at: Date.now(),
        direction: "upload",
        localPath: entry.path,
        remotePath,
        sizeBytes,
        status: "success",
        error: null,
        agentId: active.agentId,
      });
    },
    [pushRecord],
  );

  /** 上传：逐个文件串行执行；单个失败即停止并保留失败历史。 */
  const upload = useCallback(
    async (overrideEntries?: readonly LocalEntry[]) => {
      const items = overrideEntries ?? uploadEntries;
      if (!target || items.length === 0 || busy !== null) return;
      setBusy("upload");
      setUploadPercent(0);
      try {
        const total = items.length;
        for (let index = 0; index < total; index += 1) {
          const entry = items[index];
          setUploadLabel(`${index + 1}/${total} 个文件 · ${entry.name}`);
          setUploadPercent(Math.round((index / total) * UPLOAD_PERCENT_FULL));
          try {
            await uploadOne(target, entry);
          } catch (error) {
            recordFailure(
              "upload",
              entry.path,
              joinRemotePath(target.remoteDir, entry.name),
              entry.size,
              error,
            );
            throw error;
          }
        }
        setUploadPercent(UPLOAD_PERCENT_FULL);
        toast(`已上传 ${total} 个文件`, "info");
        reloadRemote(target.remoteDir);
      } catch (error) {
        toast(`上传失败：${describeTransferError(error)}`, "error");
      } finally {
        setBusy(null);
        setUploadPercent(null);
        setUploadLabel("");
      }
    },
    [busy, recordFailure, reloadRemote, target, toast, uploadEntries, uploadOne],
  );

  /** 下载单个文件：下发 → 等回执 → 按 taskId 查 loot → Rust 进程内直接落盘（零 Base64）。 */
  const downloadOne = useCallback(
    async (active: NonNullable<typeof target>, entry: RemoteEntry): Promise<void> => {
      const remotePath = joinRemotePath(active.remoteDir, entry.name);
      const result = await agentTransport.download({ agentId: active.agentId, remotePath });
      const taskId = extractTaskId(result);
      if (taskId === null) throw new Error("下载命令没有返回任务 id，无法等待回执");
      activeTaskRef.current = taskId;
      try {
        await awaitTransferWith(agentEventSource, taskId, "download");
      } finally {
        activeTaskRef.current = "";
      }
      const loot = await waitForLootForTask(
        () =>
          lootList<{ items?: unknown[] }>({
            kind: "download",
            agentId: active.agentId,
            limit: DOWNLOAD_LOOT_PAGE_LIMIT,
          }),
        taskId,
      );
      if (loot === null) {
        throw new Error(`下载 ${entry.name} 已完成，但 loot 里没有任务 ${taskId} 的记录`);
      }
      const savedPath = await lootSaveToDir<string>(loot.id, active.localDir, entry.name);
      pushRecord({
        id: nextTransferId(),
        at: Date.now(),
        direction: "download",
        localPath: savedPath || joinRemotePath(active.localDir, entry.name),
        remotePath,
        sizeBytes: loot.sizeBytes,
        status: "success",
        error: null,
        agentId: active.agentId,
      });
    },
    [pushRecord],
  );

  /** 下载：逐个文件串行执行；进度条由事件推送更新。 */
  const download = useCallback(
    async (overrideEntries?: readonly RemoteEntry[]) => {
      const items = overrideEntries ?? downloadEntries;
      if (!target || items.length === 0 || busy !== null) return;
      setBusy("download");
      setProgress(null);
      try {
        const total = items.length;
        for (const entry of items) {
          setProgress({ percent: 0, transferredBytes: 0, totalBytes: 0, label: entry.name, failed: false });
          try {
            await downloadOne(target, entry);
          } catch (error) {
            recordFailure(
              "download",
              joinRemotePath(target.localDir, entry.name),
              joinRemotePath(target.remoteDir, entry.name),
              null,
              error,
            );
            throw error;
          }
        }
        toast(`已下载 ${total} 个文件到 ${target.localDir}`, "info");
        reloadLocal(target.localDir);
      } catch (error) {
        toast(`下载失败：${describeTransferError(error)}`, "error");
      } finally {
        setBusy(null);
      }
    },
    [busy, downloadEntries, downloadOne, recordFailure, reloadLocal, target, toast],
  );

  return {
    busy,
    canUpload,
    canDownload,
    uploadPercent,
    uploadLabel,
    progress,
    upload,
    download,
    history,
  };
}
