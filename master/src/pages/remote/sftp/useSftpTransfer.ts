//! SFTP 双栏文件传输编排（与 Agent `useFileTransfer` 同构）：
//! 左侧 `LocalPane` 选本地文件 → 上传到右侧当前 SFTP 目录；
//! 右侧 SFTP 栏选远端文件 → 下载到左侧当前本地目录；全部记录统一落入传输历史。
//!
//! 传输数据面全部走 Rust 原生流式命令（`remote_sftp_upload_file` / `remote_sftp_download_file`），
//! 零 Base64，大文件字节不经过 WebView 内存。

import { useCallback, useMemo, useState } from "react";

import { useToast } from "../../../components/ui/toast";
import { describeTransferError, type TransferDirection } from "../../../lib/fileTransfer";
import { sftpApi, type SftpEntry } from "../../../lib/sftpApi";
import { nextTransferId } from "../../files/format";
import type { LocalEntry, TransferProgress } from "../../files/types";
import { useTransferHistory } from "../../files/useTransferHistory";
import { joinPath } from "./useSftp";

/** 进度百分比满值。 */
const PERCENT_FULL = 100;

/** 把本地目录和文件名安全拼接：保留 Windows 反斜杠风格，不产生双分隔符。 */
export function joinLocalPath(dir: string, name: string): string {
  const sep = dir.includes("\\") ? "\\" : "/";
  const trimmed = dir.replace(/[\\/]+$/u, "");
  // Windows 盘符根（如 "C:"）后面必须带反斜杠，避免拼出相对路径 "C:foo"。
  if (/^[a-zA-Z]:$/u.test(trimmed)) return `${trimmed}\\${name}`;
  if (trimmed === "") return `${sep}${name}`;
  return `${trimmed}${sep}${name}`;
}

/** `useSftpTransfer` 入参。 */
export interface SftpTransferOptions {
  /** 后端 SSH/SFTP 会话 id。 */
  sessionId: number;
  /** 本地当前目录绝对路径；空串表示尚未就绪。 */
  localDir: string;
  /** 远端当前目录绝对路径。 */
  remoteDir: string;
  /** 本地栏选中的文件（目录已剔除）。 */
  uploadEntries: LocalEntry[];
  /** 远端栏选中的文件（目录已剔除）。 */
  downloadEntries: SftpEntry[];
  /** 远端目录是否加载中。 */
  remoteLoading: boolean;
  /** 上传完成后刷新远端目录。 */
  reloadRemote: (path?: string) => Promise<void> | void;
  /** 下载完成后刷新本地目录。 */
  reloadLocal: (path?: string) => void;
}

/** `useSftpTransfer` 对外暴露的状态与动作（形状与 `TransferBar` / `TransferHistory` 严格对齐）。 */
export interface SftpTransferState {
  busy: TransferDirection | null;
  canUpload: boolean;
  canDownload: boolean;
  uploadPercent: number | null;
  uploadLabel: string;
  progress: TransferProgress | null;
  upload: () => Promise<void>;
  download: () => Promise<void>;
  history: ReturnType<typeof useTransferHistory>["state"];
}

/** SFTP 上传 / 下载串行编排 hook。 */
export function useSftpTransfer(options: SftpTransferOptions): SftpTransferState {
  const {
    sessionId,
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

  const target = useMemo(() => {
    if (!localDir.trim() || !remoteDir.trim()) return null;
    return { localDir: localDir.trim(), remoteDir: remoteDir.trim() };
  }, [localDir, remoteDir]);

  const canUpload = Boolean(target && uploadEntries.length > 0 && busy === null && !remoteLoading);
  const canDownload = Boolean(target && downloadEntries.length > 0 && busy === null && !remoteLoading);
  const sessionTag = `ssh-${sessionId}`;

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
        agentId: sessionTag,
      });
    },
    [pushRecord, sessionTag],
  );

  const upload = useCallback(async () => {
    if (!target || uploadEntries.length === 0 || busy !== null) return;
    setBusy("upload");
    setUploadPercent(0);
    try {
      const total = uploadEntries.length;
      for (let index = 0; index < total; index += 1) {
        const entry = uploadEntries[index];
        const remotePath = joinPath(target.remoteDir, entry.name);
        setUploadLabel(`${index + 1}/${total} 个文件 · ${entry.name}`);
        setUploadPercent(Math.round((index / total) * PERCENT_FULL));
        try {
          const written = await sftpApi.uploadFile(sessionId, entry.path, remotePath);
          pushRecord({
            id: nextTransferId(),
            at: Date.now(),
            direction: "upload",
            localPath: entry.path,
            remotePath,
            sizeBytes: written,
            status: "success",
            error: null,
            agentId: sessionTag,
          });
        } catch (error) {
          recordFailure("upload", entry.path, remotePath, entry.size, error);
          throw error;
        }
      }
      setUploadPercent(PERCENT_FULL);
      toast(`已上传 ${total} 个文件`, "info");
      await reloadRemote(target.remoteDir);
    } catch (error) {
      toast(`上传失败：${describeTransferError(error)}`, "error");
    } finally {
      setBusy(null);
      setUploadPercent(null);
      setUploadLabel("");
    }
  }, [busy, pushRecord, recordFailure, reloadRemote, sessionId, sessionTag, target, toast, uploadEntries]);

  const download = useCallback(async () => {
    if (!target || downloadEntries.length === 0 || busy !== null) return;
    setBusy("download");
    const totalBytes = downloadEntries.reduce((sum, entry) => sum + entry.size, 0);
    let completedBytes = 0;
    setProgress({
      label: `0/${downloadEntries.length} 个文件`,
      transferredBytes: 0,
      totalBytes,
      percent: 0,
      failed: false,
    });
    try {
      const total = downloadEntries.length;
      for (let index = 0; index < total; index += 1) {
        const entry = downloadEntries[index];
        const localPath = joinLocalPath(target.localDir, entry.name);
        try {
          const downloaded = await sftpApi.downloadFile(sessionId, entry.path, localPath);
          completedBytes += downloaded;
          const percent =
            totalBytes > 0
              ? Math.min(PERCENT_FULL, Math.round((completedBytes / totalBytes) * PERCENT_FULL))
              : Math.round(((index + 1) / total) * PERCENT_FULL);
          setProgress({
            label: `${index + 1}/${total} 个文件 · ${entry.name}`,
            transferredBytes: completedBytes,
            totalBytes,
            percent,
            failed: false,
          });
          pushRecord({
            id: nextTransferId(),
            at: Date.now(),
            direction: "download",
            localPath,
            remotePath: entry.path,
            sizeBytes: downloaded,
            status: "success",
            error: null,
            agentId: sessionTag,
          });
        } catch (error) {
          setProgress({
            label: `${entry.name} 下载失败`,
            transferredBytes: completedBytes,
            totalBytes,
            percent: totalBytes > 0 ? Math.round((completedBytes / totalBytes) * PERCENT_FULL) : 0,
            failed: true,
          });
          recordFailure("download", localPath, entry.path, entry.size, error);
          throw error;
        }
      }
      toast(`已下载 ${total} 个文件到 ${target.localDir}`, "info");
      reloadLocal(target.localDir);
    } catch (error) {
      toast(`下载失败：${describeTransferError(error)}`, "error");
    } finally {
      setBusy(null);
      setProgress(null);
    }
  }, [busy, downloadEntries, pushRecord, recordFailure, reloadLocal, sessionId, sessionTag, target, toast]);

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
