//! Agent FS 适配器：把 useLocalPane / useRemotePane / useFileTransfer 与
//! AgentFileDialogs 组装成统一双栏视图所需的模型。
//!
//! 这里保留 Agent 文件页原有的全部行为口径：默认远端目录跟随会话系统、
//! 「查看内容」走 Agent `cat` 只读读取、上传时禁用取消清理等。

import { useCallback, useMemo } from "react";

import { useToast } from "../../../components/ui/toast";
import { defaultRemotePath, describeTransferError } from "../../../lib/fileTransfer.ts";
import { formatBytes } from "../../../lib/payloadFormat.ts";
import { useSessions } from "../../../lib/useSessions.ts";
import { AgentFileDialogs, type AgentFileDialogMode } from "../AgentFileDialogs.tsx";
import {
  agentFsCat,
  agentFsMkdir,
  agentFsMove,
  agentFsRemove,
  validateSingleEntryName,
} from "../agentFsOps.ts";
import { joinRemotePath, parentRemotePath } from "../remoteListing.ts";
import type { LocalEntry, RemoteEntry } from "../types.ts";
import { useFileTransfer } from "../useFileTransfer.ts";
import { useLocalPane } from "../useLocalPane.ts";
import { useRemotePane } from "../useRemotePane.ts";
import { writeClipboardText } from "../../../lib/clipboard.ts";
import { createAgentRemoteView } from "./entryView.ts";
import type {
  ActiveProgress,
  DialogRequest,
  FileDialogMode,
  LocalPaneModel,
  RemotePaneModel,
  UnifiedBrowserAdapter,
} from "./types.ts";

/** 总量未知时进度百分比按满值展示：表示仍在传输，而不是卡在 0%。 */
const UNKNOWN_TOTAL_PERCENT = 100;

/** 统一视图始终显式传入待传输条目，这里给传输 hook 一个稳定空数组占位。 */
const EMPTY_LOCAL_ENTRIES: LocalEntry[] = [];
const EMPTY_REMOTE_ENTRIES: RemoteEntry[] = [];

/** 把统一弹窗模式映射为 Agent 弹窗模式；Agent 不支持的模式回落到关闭。 */
function toAgentDialogMode(mode: FileDialogMode): AgentFileDialogMode {
  if (mode === "mkdir" || mode === "rename" || mode === "delete" || mode === "view") {
    return mode;
  }
  return null;
}

/** 组装 Agent FS 适配器的入参。 */
export interface AgentFsAdapterOptions {
  /** 目标 agent id；空串表示未选择会话。 */
  agentId: string;
}

/** 构造 Agent FS 适配器：所有状态与动作都由对应 hook 提供。 */
export function useAgentFsAdapter({ agentId }: AgentFsAdapterOptions): UnifiedBrowserAdapter<RemoteEntry> {
  const toast = useToast();
  const { sessions, error: sessionsError } = useSessions();
  const remoteOs = useMemo(() => sessions.find((row) => row.id === agentId)?.os ?? "", [agentId, sessions]);
  const homeRoot = useMemo(() => defaultRemotePath(remoteOs), [remoteOs]);

  const localPane = useLocalPane();
  const remotePane = useRemotePane({ agentId, remoteOs });

  const localDir = localPane.listing?.path ?? "";
  const remoteDir = remotePane.listing?.path?.trim() || remotePane.pathInput.trim();
  const remoteParent = useMemo(() => parentRemotePath(remoteDir), [remoteDir]);
  const canRemoteGoUp = Boolean(agentId && remoteDir && remoteParent !== remoteDir);
  const remoteView = useMemo(() => createAgentRemoteView(remoteDir), [remoteDir]);

  /** 复制查看弹窗里的只读文件内容并给出提示。 */
  const handleCopyContent = useCallback(
    async (text: string) => {
      const ok = await writeClipboardText(text);
      toast(ok ? "已复制文件内容" : "复制内容失败", ok ? "info" : "error");
    },
    [toast],
  );

  // ── 远端文件变更动作（新建目录 / 重命名 / 删除 / 查看） ──────────────────────
  const dialogActions = useMemo(
    () => ({
      remoteDir,
      createDir: async (rawName: string): Promise<string | null> => {
        if (!agentId || !remoteDir) return "尚未连接到有效的远端目录";
        try {
          const name = validateSingleEntryName(rawName);
          const targetPath = joinRemotePath(remoteDir, name);
          await agentFsMkdir(agentId, targetPath);
          toast(`已创建目录：${name}`, "info");
          remotePane.load(remoteDir);
          return null;
        } catch (reason: unknown) {
          return describeTransferError(reason);
        }
      },
      renameEntry: async (entry: RemoteEntry, rawName: string): Promise<string | null> => {
        if (!agentId || !remoteDir) return "尚未连接到有效的远端目录";
        try {
          const name = validateSingleEntryName(rawName);
          if (name === entry.name) return null;
          const fromPath = joinRemotePath(remoteDir, entry.name);
          const toPath = joinRemotePath(remoteDir, name);
          await agentFsMove(agentId, fromPath, toPath);
          toast(`已重命名为：${name}`, "info");
          remotePane.load(remoteDir);
          return null;
        } catch (reason: unknown) {
          return describeTransferError(reason);
        }
      },
      removeEntries: async (entries: readonly RemoteEntry[]): Promise<string | null> => {
        if (!agentId || !remoteDir) return "尚未连接到有效的远端目录";
        try {
          for (const entry of entries) {
            const targetPath = joinRemotePath(remoteDir, entry.name);
            await agentFsRemove(agentId, targetPath);
          }
          toast(entries.length === 1 ? `已删除：${entries[0].name}` : `已删除 ${entries.length} 项`, "info");
          remotePane.load(remoteDir);
          return null;
        } catch (reason: unknown) {
          return describeTransferError(reason);
        }
      },
      readText: async (
        entry: RemoteEntry,
      ): Promise<{ ok: true; text: string } | { ok: false; reason: string }> => {
        if (!agentId || !remoteDir) return { ok: false, reason: "尚未连接到有效的远端目录" };
        try {
          const targetPath = joinRemotePath(remoteDir, entry.name);
          const res = await agentFsCat(agentId, targetPath);
          return { ok: true, text: res.output };
        } catch (reason: unknown) {
          return { ok: false, reason: describeTransferError(reason) };
        }
      },
      onCopyText: handleCopyContent,
    }),
    [agentId, handleCopyContent, remoteDir, remotePane.load, toast],
  );

  const transfer = useFileTransfer({
    agentId,
    localDir,
    remoteDir,
    uploadEntries: EMPTY_LOCAL_ENTRIES,
    downloadEntries: EMPTY_REMOTE_ENTRIES,
    remoteLoading: remotePane.loading,
    reloadRemote: remotePane.load,
    reloadLocal: localPane.load,
  });

  // ── 底部状态条进度计算 ───────────────────────────────────────────────────────
  const activeProgress = useMemo<ActiveProgress | null>(() => {
    const speedPart =
      transfer.speedBytesPerSec && transfer.speedBytesPerSec > 0
        ? ` · ${formatBytes(transfer.speedBytesPerSec)}/s`
        : "";
    if (transfer.busy === "upload" && transfer.uploadPercent !== null) {
      const p = transfer.progress;
      const bytesPart =
        p && p.totalBytes > 0 ? ` · ${formatBytes(p.transferredBytes)} / ${formatBytes(p.totalBytes)}` : "";
      const percent = p && p.totalBytes > 0 ? p.percent : transfer.uploadPercent;
      return {
        label: `上传中 ${percent}%${bytesPart}${speedPart}${transfer.uploadLabel ? ` · ${transfer.uploadLabel}` : ""}`,
        percent,
        failed: false,
      };
    }
    if (transfer.busy === "download" && transfer.progress) {
      const p = transfer.progress;
      const bytesPart =
        p.totalBytes > 0
          ? ` · ${formatBytes(p.transferredBytes)} / ${formatBytes(p.totalBytes)}`
          : p.label
            ? ` · ${p.label}`
            : "";
      return {
        label: `下载中 ${p.percent}%${bytesPart}${speedPart}`,
        percent: p.totalBytes > 0 ? p.percent : UNKNOWN_TOTAL_PERCENT,
        failed: p.failed,
      };
    }
    return null;
  }, [
    transfer.busy,
    transfer.progress,
    transfer.speedBytesPerSec,
    transfer.uploadLabel,
    transfer.uploadPercent,
  ]);

  const local: LocalPaneModel = {
    entries: localPane.entries,
    listing: localPane.listing,
    loading: localPane.loading,
    error: localPane.error,
    pathInput: localPane.pathInput,
    setPathInput: localPane.setPathInput,
    load: localPane.load,
    retry: localPane.reload,
  };

  const remote: RemotePaneModel<RemoteEntry> = {
    entries: remotePane.entries,
    loading: remotePane.loading,
    error: remotePane.error ?? sessionsError,
    loadFailed: Boolean(remotePane.error),
    dir: remoteDir,
    ready: Boolean(agentId),
    unavailableText: agentId ? null : "请选择目标会话",
    pathInput: remotePane.pathInput,
    setPathInput: remotePane.setPathInput,
    submitPath: () => remotePane.load(remotePane.pathInput),
    refresh: () => remotePane.reload(),
    retry: () => remotePane.reload(),
    canGoUp: canRemoteGoUp,
    goUp: () => remotePane.load(remoteParent),
    enter: (entry) => remotePane.load(remoteView.path(entry)),
    homeDir: homeRoot,
    goHome: () => remotePane.load(homeRoot),
    homeAriaLabel: "回到远端默认目录",
    homeButtonTitle: `回到默认目录 (${homeRoot})`,
    homeMenuLabel: `回到默认目录 (${homeRoot})`,
    emptyText: "当前目录为空（右键可新建目录或刷新）",
    errorEmptyText: "目录读取失败",
    filterEmptyText: "没有匹配的远端文件",
    view: remoteView,
    fileAction: { mode: "view", disabled: !agentId || remotePane.loading },
    menu: {
      canCreateFile: false,
      createDirDisabled: !agentId || !remoteDir || remotePane.loading,
      renameDisabled: !agentId || remotePane.loading,
      deleteDisabled: !agentId || remotePane.loading,
      refreshDisabled: !agentId || remotePane.loading,
      downloadBlocked: remotePane.loading,
      uploadBlocked: !agentId || !remoteDir,
    },
    uploadTargetLabel: remoteDir || "当前目录",
    footerHint: "右键下载 / 查看 / 新建 / 删除 · 双击查看",
    statusHint:
      "左栏右键可上传到远端；右栏右键可下载、查看内容、新建目录、重命名、删除（支持 Ctrl / Shift 多选）",
    selectionScopeKey: `${agentId}\u0000${remoteDir}`,
  };

  const renderDialogs = (request: DialogRequest<RemoteEntry> | null, onClose: () => void) => (
    <AgentFileDialogs
      actions={dialogActions}
      selected={request?.primary ?? null}
      selectedItems={request?.targets ?? []}
      mode={request ? toAgentDialogMode(request.mode) : null}
      onClose={onClose}
    />
  );

  return {
    rootLabel: "Agent 文件管理",
    local,
    remote,
    transfer: {
      busy: transfer.busy,
      progress: activeProgress,
      canCancel: transfer.canCancel,
      cancel: transfer.cancelTransfer,
      upload: (entries) => void transfer.upload([...entries]),
      download: (entries) => void transfer.download([...entries]),
      history: transfer.history,
    },
    renderDialogs,
  };
}
