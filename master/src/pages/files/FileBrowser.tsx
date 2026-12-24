//! Agent 双栏文件管理主视图：对齐 SSH SFTP 的极简双栏体验（左本地 / 右远端）
//! + 完整右键菜单 + 快捷键（F5 / F2 / Del / Backspace）+ 底部 32px 紧凑状态条。
//!
//! 少按钮设计：每栏仅保留 1 行 38px 地址栏（上级 / 主目录 / 刷新 / 路径回车跳转 / 筛选），
//! 上传、下载、查看内容、新建目录、重命名、删除、复制路径全部收进右键菜单与快捷键；
//! 传输记录默认收起为底栏抽屉开关，不侵占浏览区高度。

import { invoke } from "@tauri-apps/api/core";
import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  type FormEvent,
  type KeyboardEvent,
  type MouseEvent,
} from "react";
import {
  ArrowDown,
  ArrowUp,
  Copy,
  Download,
  Eye,
  File as FileIcon,
  Folder,
  FolderOpen,
  FolderPlus,
  History,
  Home,
  Pencil,
  RefreshCw,
  Trash2,
  Upload,
} from "lucide-react";

import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { useToast } from "../../components/ui/toast";
import { CMD } from "../../lib/commands.ts";
import { defaultRemotePath, describeTransferError } from "../../lib/fileTransfer.ts";
import { formatBytes } from "../../lib/payloadFormat.ts";
import { applySelectionClick } from "../../lib/transferSelection.ts";
import { useSessions } from "../../lib/useSessions.ts";
import {
  SftpContextMenu,
  type ContextMenuEntry,
  type ContextMenuState,
} from "../remote/sftp/SftpContextMenu";
import "../remote/sftp/sftp.css";
import { AgentFileDialogs, type AgentFileDialogMode } from "./AgentFileDialogs.tsx";
import {
  agentFsCat,
  agentFsMkdir,
  agentFsMove,
  agentFsRemove,
  parseRemoteModifiedMs,
  parseRemoteSize,
  validateSingleEntryName,
} from "./agentFsOps.ts";
import { formatLocalTime } from "./format.ts";
import { joinRemotePath, parentRemotePath } from "./remoteListing.ts";
import { TransferHistory } from "./TransferHistory.tsx";
import type { LocalEntry, RemoteEntry } from "./types.ts";
import { useFileTransfer } from "./useFileTransfer.ts";
import { useLocalPane } from "./useLocalPane.ts";
import { useRemotePane } from "./useRemotePane.ts";

/** 排序字段。 */
type SortKey = "name" | "size" | "modified";
/** 排序方向。 */
type SortDir = "asc" | "desc";

/** 主视图入参。 */
export interface FileBrowserProps {
  /** 目标 agent id（由工作台一级标签固定）。 */
  agentId: string;
  /** 工作台内是否当前可见；隐藏时不上报选中文件到 AI 上下文（W17）。 */
  active?: boolean;
}

/** 通用排序 + 关键词筛选（目录始终排在文件之前，口径与 SFTP 完全一致）。 */
function sortAndFilter<T extends { name: string; isDir: boolean }>(
  items: readonly T[],
  getSize: (item: T) => number,
  getModified: (item: T) => number,
  filter: string,
  sortKey: SortKey,
  sortDir: SortDir,
): T[] {
  const needle = filter.trim().toLowerCase();
  const filtered = needle
    ? items.filter((item) => item.name.toLowerCase().includes(needle))
    : [...items];
  const factor = sortDir === "asc" ? 1 : -1;
  return filtered.sort((left, right) => {
    if (left.isDir !== right.isDir) return left.isDir ? -1 : 1;
    let cmp = 0;
    if (sortKey === "name") {
      cmp = left.name.localeCompare(right.name, undefined, { numeric: true, sensitivity: "base" });
    } else if (sortKey === "size") {
      cmp = getSize(left) - getSize(right);
    } else {
      cmp = getModified(left) - getModified(right);
    }
    return cmp * factor;
  });
}

/** 写入系统剪贴板（优先 Tauri 命令，失败回落浏览器 API）。 */
async function copyClipboardText(text: string): Promise<boolean> {
  try {
    await invoke<void>(CMD.systemClipboardWriteText, { text });
    return true;
  } catch {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }
}

/** Agent 双栏文件管理主视图。 */
export function FileBrowser({ agentId, active = true }: FileBrowserProps) {
  const toast = useToast();
  const { sessions, error: sessionsError } = useSessions();
  const remoteOs = useMemo(
    () => sessions.find((row) => row.id === agentId)?.os ?? "",
    [agentId, sessions],
  );
  const homeRoot = useMemo(() => defaultRemotePath(remoteOs), [remoteOs]);

  const localPane = useLocalPane();
  const remotePane = useRemotePane({ agentId, remoteOs });

  // ── 筛选、排序、多选与交互态（与 SSH SftpBrowser 保持一致） ──────────────────
  const [localFilter, setLocalFilter] = useState("");
  const [localSort, setLocalSort] = useState<{ key: SortKey; dir: SortDir }>({
    key: "name",
    dir: "asc",
  });
  const [localSelected, setLocalSelected] = useState<ReadonlySet<string>>(new Set());
  const [localAnchor, setLocalAnchor] = useState<string | null>(null);

  const [remoteFilter, setRemoteFilter] = useState("");
  const [remoteSort, setRemoteSort] = useState<{ key: SortKey; dir: SortDir }>({
    key: "name",
    dir: "asc",
  });
  const [remoteSelected, setRemoteSelected] = useState<ReadonlySet<string>>(new Set());
  const [remoteAnchor, setRemoteAnchor] = useState<string | null>(null);

  const [dialog, setDialog] = useState<AgentFileDialogMode>(null);
  const [dialogPrimary, setDialogPrimary] = useState<RemoteEntry | null>(null);
  const [dialogTargets, setDialogTargets] = useState<RemoteEntry[]>([]);
  const [menu, setMenu] = useState<ContextMenuState | null>(null);
  const [historyOpen, setHistoryOpen] = useState(false);

  const localDir = localPane.listing?.path ?? "";
  const remoteDir = remotePane.listing?.path?.trim() || remotePane.pathInput.trim();
  const remoteParent = useMemo(() => parentRemotePath(remoteDir), [remoteDir]);
  const canRemoteGoUp = Boolean(agentId && remoteDir && remoteParent !== remoteDir);

  // 切换目录时清空旧选区，避免跨目录残留误操作。
  useEffect(() => {
    setLocalSelected(new Set());
    setLocalAnchor(null);
  }, [localDir]);

  useEffect(() => {
    setRemoteSelected(new Set());
    setRemoteAnchor(null);
  }, [agentId, remoteDir]);

  // 刷新目录后剔除已不存在的选中项。
  useEffect(() => {
    const valid = new Set(remotePane.entries.map((entry) => entry.name));
    setRemoteSelected((prev) => {
      const next = new Set<string>();
      for (const name of prev) {
        if (valid.has(name)) next.add(name);
      }
      return next.size === prev.size ? prev : next;
    });
  }, [remotePane.entries]);

  const localVisible = useMemo(
    () =>
      sortAndFilter(
        localPane.entries,
        (item) => item.size,
        (item) => item.modifiedMs ?? 0,
        localFilter,
        localSort.key,
        localSort.dir,
      ),
    [localFilter, localPane.entries, localSort.dir, localSort.key],
  );

  const remoteVisible = useMemo(
    () =>
      sortAndFilter(
        remotePane.entries,
        (item) => parseRemoteSize(item.size),
        (item) => parseRemoteModifiedMs(item.modified),
        remoteFilter,
        remoteSort.key,
        remoteSort.dir,
      ),
    [remoteFilter, remotePane.entries, remoteSort.dir, remoteSort.key],
  );

  const selectedLocalEntries = useMemo(
    () => localVisible.filter((entry) => localSelected.has(entry.path)),
    [localSelected, localVisible],
  );
  const selectedLocalFiles = useMemo(
    () => selectedLocalEntries.filter((entry) => !entry.isDir),
    [selectedLocalEntries],
  );

  const selectedRemoteEntries = useMemo(
    () => remoteVisible.filter((entry) => remoteSelected.has(entry.name)),
    [remoteSelected, remoteVisible],
  );
  const selectedRemoteFiles = useMemo(
    () => selectedRemoteEntries.filter((entry) => !entry.isDir),
    [selectedRemoteEntries],
  );

  // 文件页 → AI 上下文：单选唯一文件时上报给右侧 AI 面板（W17 隐藏标签不上报）。
  const contextFile =
    selectedRemoteFiles.length === 1
      ? {
          label: selectedRemoteFiles[0].name,
          path: remoteDir
            ? joinRemotePath(remoteDir, selectedRemoteFiles[0].name)
            : selectedRemoteFiles[0].name,
        }
      : selectedLocalFiles.length === 1
        ? { label: selectedLocalFiles[0].name, path: selectedLocalFiles[0].path }
        : null;

  useEffect(() => {
    if (!active || !contextFile) return;
    window.dispatchEvent(
      new CustomEvent("smartlink:ai-context", {
        detail: { kind: "file", label: contextFile.label, payload: { path: contextFile.path } },
      }),
    );
  }, [active, contextFile?.label, contextFile?.path]);

  const transfer = useFileTransfer({
    agentId,
    localDir,
    remoteDir,
    uploadEntries: selectedLocalFiles,
    downloadEntries: selectedRemoteFiles,
    remoteLoading: remotePane.loading,
    reloadRemote: remotePane.load,
    reloadLocal: localPane.load,
  });

  // ── 辅助操作 ─────────────────────────────────────────────────────────────────
  const handleCopyPath = useCallback(
    async (value: string) => {
      const ok = await copyClipboardText(value);
      toast(ok ? `已复制路径：${value}` : "复制路径失败", ok ? "info" : "error");
    },
    [toast],
  );

  const handleCopyContent = useCallback(
    async (text: string) => {
      const ok = await copyClipboardText(text);
      toast(ok ? "已复制文件内容" : "复制内容失败", ok ? "info" : "error");
    },
    [toast],
  );

  const openDialog = useCallback(
    (
      mode: AgentFileDialogMode,
      primary: RemoteEntry | null = null,
      targets: RemoteEntry[] = [],
    ) => {
      setDialogPrimary(primary);
      setDialogTargets(targets);
      setDialog(mode);
    },
    [],
  );

  const toggleSort = (
    setter: React.Dispatch<React.SetStateAction<{ key: SortKey; dir: SortDir }>>,
    key: SortKey,
  ) => {
    setter((prev) =>
      prev.key === key ? { key, dir: prev.dir === "asc" ? "desc" : "asc" } : { key, dir: "asc" },
    );
  };

  const renderSortIcon = (state: { key: SortKey; dir: SortDir }, key: SortKey) => {
    if (state.key !== key) return null;
    return state.dir === "asc" ? (
      <ArrowUp className="sftp-sort-icon" aria-hidden="true" />
    ) : (
      <ArrowDown className="sftp-sort-icon" aria-hidden="true" />
    );
  };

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
          toast(
            entries.length === 1 ? `已删除：${entries[0].name}` : `已删除 ${entries.length} 项`,
            "info",
          );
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

  // ── 本地栏交互 ───────────────────────────────────────────────────────────────
  const handleLocalRowClick = (entry: LocalEntry, event: MouseEvent<HTMLTableRowElement>) => {
    const result = applySelectionClick({
      selected: localSelected,
      visibleKeys: localVisible.map((item) => item.path),
      anchorKey: localAnchor,
      click: {
        key: entry.path,
        ctrl: event.ctrlKey || event.metaKey,
        shift: event.shiftKey,
      },
    });
    setLocalSelected(result.selected);
    setLocalAnchor(result.anchorKey);
  };

  const handleLocalContextMenu = (
    event: MouseEvent<HTMLElement>,
    entry: LocalEntry | null,
  ) => {
    event.preventDefault();
    event.stopPropagation();

    let effectiveEntries = selectedLocalEntries;
    if (entry) {
      if (!localSelected.has(entry.path)) {
        setLocalSelected(new Set([entry.path]));
        setLocalAnchor(entry.path);
        effectiveEntries = [entry];
      }
    }
    const effectiveFiles = effectiveEntries.filter((item) => !item.isDir);
    const items: ContextMenuEntry[] = [];

    if (entry) {
      if (entry.isDir && effectiveEntries.length === 1) {
        items.push({
          kind: "item",
          id: "local-open",
          label: "进入目录",
          icon: <FolderOpen className="size-3.5" />,
          onSelect: () => localPane.load(entry.path),
        });
      }
      if (effectiveFiles.length > 0) {
        items.push({
          kind: "item",
          id: "local-upload",
          label:
            effectiveFiles.length === 1
              ? `上传到远端 (${remoteDir || "当前目录"})`
              : `上传 ${effectiveFiles.length} 个文件到远端`,
          icon: <Upload className="size-3.5" />,
          disabled: transfer.busy !== null || remotePane.loading || !agentId || !remoteDir,
          onSelect: () => void transfer.upload(effectiveFiles),
        });
      }
      items.push({
        kind: "item",
        id: "local-copy-path",
        label: "复制本地路径",
        icon: <Copy className="size-3.5" />,
        onSelect: () => void handleCopyPath(entry.path),
      });
      items.push({ kind: "separator", id: "local-sep-1" });
    }

    items.push({
      kind: "item",
      id: "local-refresh",
      label: "刷新本地目录",
      icon: <RefreshCw className="size-3.5" />,
      shortcut: "F5",
      onSelect: () => localPane.load(localDir || undefined),
    });
    if (localPane.listing?.parent) {
      const parent = localPane.listing.parent;
      items.push({
        kind: "item",
        id: "local-up",
        label: "返回上级目录",
        icon: <ArrowUp className="size-3.5" />,
        onSelect: () => localPane.load(parent),
      });
    }
    if (!entry && localDir) {
      items.push({
        kind: "item",
        id: "local-copy-dir",
        label: "复制当前目录路径",
        icon: <Copy className="size-3.5" />,
        onSelect: () => void handleCopyPath(localDir),
      });
    }

    setMenu({ x: event.clientX, y: event.clientY, items });
  };

  // ── 远端栏交互 ───────────────────────────────────────────────────────────────
  const handleRemoteRowClick = (entry: RemoteEntry, event: MouseEvent<HTMLTableRowElement>) => {
    const result = applySelectionClick({
      selected: remoteSelected,
      visibleKeys: remoteVisible.map((item) => item.name),
      anchorKey: remoteAnchor,
      click: {
        key: entry.name,
        ctrl: event.ctrlKey || event.metaKey,
        shift: event.shiftKey,
      },
    });
    setRemoteSelected(result.selected);
    setRemoteAnchor(result.anchorKey);
  };

  const handleRemoteContextMenu = (
    event: MouseEvent<HTMLElement>,
    entry: RemoteEntry | null,
  ) => {
    event.preventDefault();
    event.stopPropagation();

    let effectiveEntries = selectedRemoteEntries;
    if (entry) {
      if (!remoteSelected.has(entry.name)) {
        setRemoteSelected(new Set([entry.name]));
        setRemoteAnchor(entry.name);
        effectiveEntries = [entry];
      }
    }
    const effectiveFiles = effectiveEntries.filter((item) => !item.isDir);
    const items: ContextMenuEntry[] = [];

    if (entry) {
      const fullPath = joinRemotePath(remoteDir, entry.name);
      if (entry.isDir && effectiveEntries.length === 1) {
        items.push({
          kind: "item",
          id: "remote-open",
          label: "进入目录",
          icon: <FolderOpen className="size-3.5" />,
          onSelect: () => remotePane.load(fullPath),
        });
      }
      if (effectiveFiles.length > 0) {
        items.push({
          kind: "item",
          id: "remote-download",
          label:
            effectiveFiles.length === 1
              ? "下载到本地当前目录"
              : `下载 ${effectiveFiles.length} 个文件到本地`,
          icon: <Download className="size-3.5" />,
          disabled: transfer.busy !== null || !localDir || remotePane.loading,
          onSelect: () => void transfer.download(effectiveFiles),
        });
      }
      if (!entry.isDir && effectiveEntries.length === 1) {
        items.push({
          kind: "item",
          id: "remote-view",
          label: "查看内容",
          icon: <Eye className="size-3.5" />,
          disabled: !agentId || remotePane.loading,
          onSelect: () => openDialog("view", entry),
        });
      }
      if (effectiveEntries.length === 1) {
        items.push({
          kind: "item",
          id: "remote-rename",
          label: "重命名",
          icon: <Pencil className="size-3.5" />,
          shortcut: "F2",
          disabled: !agentId || remotePane.loading,
          onSelect: () => openDialog("rename", entry),
        });
      }
      items.push({
        kind: "item",
        id: "remote-copy-path",
        label: "复制远端路径",
        icon: <Copy className="size-3.5" />,
        onSelect: () => void handleCopyPath(fullPath),
      });
      items.push({ kind: "separator", id: "remote-sep-1" });
      items.push({
        kind: "item",
        id: "remote-delete",
        label:
          effectiveEntries.length === 1
            ? entry.isDir
              ? "删除目录"
              : "删除文件"
            : `删除选中的 ${effectiveEntries.length} 项`,
        icon: <Trash2 className="size-3.5" />,
        shortcut: "Del",
        danger: true,
        disabled: !agentId || remotePane.loading,
        onSelect: () => openDialog("delete", entry, effectiveEntries),
      });
      items.push({ kind: "separator", id: "remote-sep-2" });
    }

    items.push({
      kind: "item",
      id: "remote-mkdir",
      label: "新建目录",
      icon: <FolderPlus className="size-3.5" />,
      disabled: !agentId || !remoteDir || remotePane.loading,
      onSelect: () => openDialog("mkdir"),
    });
    items.push({ kind: "separator", id: "remote-sep-3" });
    items.push({
      kind: "item",
      id: "remote-refresh",
      label: "刷新远端目录",
      icon: <RefreshCw className="size-3.5" />,
      shortcut: "F5",
      disabled: !agentId || remotePane.loading,
      onSelect: () => remotePane.reload(),
    });
    if (canRemoteGoUp) {
      items.push({
        kind: "item",
        id: "remote-up",
        label: "返回上级目录",
        icon: <ArrowUp className="size-3.5" />,
        onSelect: () => remotePane.load(remoteParent),
      });
    }
    if (remoteDir && remoteDir !== homeRoot) {
      items.push({
        kind: "item",
        id: "remote-home",
        label: `回到默认目录 (${homeRoot})`,
        icon: <Home className="size-3.5" />,
        onSelect: () => remotePane.load(homeRoot),
      });
    }
    if (!entry && remoteDir) {
      items.push({
        kind: "item",
        id: "remote-copy-dir",
        label: "复制当前目录路径",
        icon: <Copy className="size-3.5" />,
        onSelect: () => void handleCopyPath(remoteDir),
      });
    }

    setMenu({ x: event.clientX, y: event.clientY, items });
  };

  const handleRemoteKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "F5") {
      event.preventDefault();
      remotePane.reload();
    } else if (event.key === "F2" && selectedRemoteEntries.length === 1) {
      event.preventDefault();
      openDialog("rename", selectedRemoteEntries[0]);
    } else if (event.key === "Delete" && selectedRemoteEntries.length > 0) {
      event.preventDefault();
      openDialog("delete", selectedRemoteEntries[0], selectedRemoteEntries);
    } else if (event.key === "Backspace" && canRemoteGoUp) {
      event.preventDefault();
      remotePane.load(remoteParent);
    }
  };

  const handleLocalPathSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    localPane.load(localPane.pathInput.trim() || undefined);
  };

  const handleRemotePathSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    remotePane.load(remotePane.pathInput);
  };

  // ── 底部状态条进度计算 ───────────────────────────────────────────────────────
  const activeProgress = useMemo(() => {
    const speedPart =
      transfer.speedBytesPerSec && transfer.speedBytesPerSec > 0
        ? ` · ${formatBytes(transfer.speedBytesPerSec)}/s`
        : "";
    if (transfer.busy === "upload" && transfer.uploadPercent !== null) {
      const p = transfer.progress;
      const bytesPart =
        p && p.totalBytes > 0
          ? ` · ${formatBytes(p.transferredBytes)} / ${formatBytes(p.totalBytes)}`
          : "";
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
        percent: p.totalBytes > 0 ? p.percent : 100,
        failed: p.failed,
      };
    }
    return null;
  }, [transfer.busy, transfer.progress, transfer.speedBytesPerSec, transfer.uploadLabel, transfer.uploadPercent]);

  const historyCount = transfer.history.records.length;
  const remoteBannerError = remotePane.error ?? sessionsError;

  return (
    <div className="sftp-shell" aria-label="Agent 文件管理">
      <div className="sftp-dual">
        {/* ── 左栏：本地文件 ─────────────────────────────────────────── */}
        <section className="sftp-pane" aria-label="本地文件">
          <header className="sftp-bar">
            <span className="sftp-badge">本地</span>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!localPane.listing?.parent || localPane.loading}
              onClick={() => localPane.listing?.parent && localPane.load(localPane.listing.parent)}
              title="返回上级目录"
              aria-label="返回本地上级目录"
            >
              <ArrowUp className="size-3.5" />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={localPane.loading}
              onClick={() => localPane.load(localDir || undefined)}
              title="刷新本地目录"
              aria-label="刷新本地目录"
            >
              <RefreshCw className={localPane.loading ? "size-3.5 animate-spin" : "size-3.5"} />
            </Button>
            <form className="min-w-0 flex-1" onSubmit={handleLocalPathSubmit}>
              <Input
                className="h-7 w-full font-mono text-xs"
                value={localPane.pathInput}
                onChange={(event) => localPane.setPathInput(event.target.value)}
                placeholder="输入本地路径后回车…"
                aria-label="本地目录路径"
                spellCheck={false}
              />
            </form>
            <Input
              className="h-7 w-24 shrink-0 text-xs"
              value={localFilter}
              onChange={(event) => setLocalFilter(event.target.value)}
              placeholder="筛选…"
              aria-label="筛选本地文件"
            />
          </header>

          {localPane.error ? (
            <div className="sftp-banner" role="alert">
              <span className="min-w-0 flex-1 truncate" title={localPane.error}>
                {localPane.error}
              </span>
              <Button variant="soft" size="sm" type="button" onClick={localPane.reload}>
                重试
              </Button>
            </div>
          ) : null}

          <div
            className="sftp-scroll"
            tabIndex={0}
            onContextMenu={(event) => handleLocalContextMenu(event, null)}
            onKeyDown={(event) => {
              if (event.key === "F5") {
                event.preventDefault();
                localPane.load(localDir || undefined);
              } else if (event.key === "Backspace" && localPane.listing?.parent) {
                event.preventDefault();
                localPane.load(localPane.listing.parent);
              }
            }}
          >
            {localPane.loading && !localPane.listing ? (
              <p className="sftp-empty">正在读取本地目录…</p>
            ) : localVisible.length === 0 ? (
              <p className="sftp-empty">
                {localFilter.trim() ? "没有匹配的本地文件" : "当前目录为空（右键可刷新或返回上级）"}
              </p>
            ) : (
              <table className="sftp-table">
                <thead>
                  <tr>
                    <th className="sftp-col-name" onClick={() => toggleSort(setLocalSort, "name")}>
                      名称{renderSortIcon(localSort, "name")}
                    </th>
                    <th className="sftp-col-size" onClick={() => toggleSort(setLocalSort, "size")}>
                      大小{renderSortIcon(localSort, "size")}
                    </th>
                    <th
                      className="sftp-col-time"
                      onClick={() => toggleSort(setLocalSort, "modified")}
                    >
                      修改时间{renderSortIcon(localSort, "modified")}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {localVisible.map((entry) => {
                    const isSelected = localSelected.has(entry.path);
                    return (
                      <tr
                        key={entry.path}
                        className={`sftp-row${isSelected ? " is-selected" : ""}${entry.isDir ? " is-dir" : ""}`}
                        onClick={(event) => handleLocalRowClick(entry, event)}
                        onDoubleClick={() => {
                          if (entry.isDir) localPane.load(entry.path);
                        }}
                        onContextMenu={(event) => handleLocalContextMenu(event, entry)}
                        title={entry.path}
                      >
                        <td className="sftp-col-name">
                          <span className="sftp-name">
                            {entry.isDir ? (
                              <Folder className="sftp-icon is-dir" aria-hidden="true" />
                            ) : (
                              <FileIcon className="sftp-icon" aria-hidden="true" />
                            )}
                            <span className="sftp-name-text">{entry.name}</span>
                          </span>
                        </td>
                        <td className="sftp-col-size">
                          {entry.isDir ? "—" : formatBytes(entry.size)}
                        </td>
                        <td className="sftp-col-time">{formatLocalTime(entry.modifiedMs)}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>

          <footer className="sftp-foot">
            <span>
              共 {localVisible.length} 项
              {selectedLocalEntries.length > 0 ? ` · 已选 ${selectedLocalEntries.length} 项` : ""}
            </span>
            <span className="sftp-foot-hint">右键上传 / 打开</span>
          </footer>
        </section>

        {/* ── 右栏：远端 Agent 文件 ──────────────────────────────────── */}
        <section className="sftp-pane" aria-label="远端文件">
          <header className="sftp-bar">
            <span className="sftp-badge is-remote">远端</span>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!canRemoteGoUp || remotePane.loading}
              onClick={() => remotePane.load(remoteParent)}
              title="返回上级目录"
              aria-label="返回远端上级目录"
            >
              <ArrowUp className="size-3.5" />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!agentId || remotePane.loading}
              onClick={() => remotePane.load(homeRoot)}
              title={`回到默认目录 (${homeRoot})`}
              aria-label="回到远端默认目录"
            >
              <Home className="size-3.5" />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!agentId || remotePane.loading}
              onClick={remotePane.reload}
              title="刷新远端目录"
              aria-label="刷新远端目录"
            >
              <RefreshCw className={remotePane.loading ? "size-3.5 animate-spin" : "size-3.5"} />
            </Button>
            <form className="min-w-0 flex-1" onSubmit={handleRemotePathSubmit}>
              <Input
                className="h-7 w-full font-mono text-xs"
                value={remotePane.pathInput}
                onChange={(event) => remotePane.setPathInput(event.target.value)}
                placeholder="输入远端路径后回车…"
                aria-label="远端目录路径"
                spellCheck={false}
                disabled={!agentId}
              />
            </form>
            <Input
              className="h-7 w-24 shrink-0 text-xs"
              value={remoteFilter}
              onChange={(event) => setRemoteFilter(event.target.value)}
              placeholder="筛选…"
              aria-label="筛选远端文件"
            />
          </header>

          {remoteBannerError ? (
            <div className="sftp-banner" role="alert">
              <span className="min-w-0 flex-1 truncate" title={remoteBannerError}>
                {remoteBannerError}
              </span>
              <Button variant="soft" size="sm" type="button" onClick={remotePane.reload}>
                重试
              </Button>
            </div>
          ) : null}

          <div
            className="sftp-scroll"
            tabIndex={0}
            onContextMenu={(event) => handleRemoteContextMenu(event, null)}
            onKeyDown={handleRemoteKeyDown}
          >
            {!agentId ? (
              <p className="sftp-empty">请选择目标会话</p>
            ) : remotePane.loading && remotePane.entries.length === 0 ? (
              <p className="sftp-empty">正在读取远端目录…</p>
            ) : remoteVisible.length === 0 ? (
              <p className="sftp-empty">
                {remoteFilter.trim()
                  ? "没有匹配的远端文件"
                  : remotePane.error
                    ? "目录读取失败"
                    : "当前目录为空（右键可新建目录或刷新）"}
              </p>
            ) : (
              <table className="sftp-table">
                <thead>
                  <tr>
                    <th className="sftp-col-name" onClick={() => toggleSort(setRemoteSort, "name")}>
                      名称{renderSortIcon(remoteSort, "name")}
                    </th>
                    <th className="sftp-col-size" onClick={() => toggleSort(setRemoteSort, "size")}>
                      大小{renderSortIcon(remoteSort, "size")}
                    </th>
                    <th
                      className="sftp-col-time"
                      onClick={() => toggleSort(setRemoteSort, "modified")}
                    >
                      修改时间{renderSortIcon(remoteSort, "modified")}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {remoteVisible.map((entry) => {
                    const isSelected = remoteSelected.has(entry.name);
                    const fullPath = joinRemotePath(remoteDir, entry.name);
                    const parsedSize = parseRemoteSize(entry.size);
                    return (
                      <tr
                        key={entry.name}
                        className={`sftp-row${isSelected ? " is-selected" : ""}${entry.isDir ? " is-dir" : ""}`}
                        onClick={(event) => handleRemoteRowClick(entry, event)}
                        onDoubleClick={() => {
                          if (entry.isDir) {
                            remotePane.load(fullPath);
                          } else {
                            openDialog("view", entry);
                          }
                        }}
                        onContextMenu={(event) => handleRemoteContextMenu(event, entry)}
                        title={fullPath}
                      >
                        <td className="sftp-col-name">
                          <span className="sftp-name">
                            {entry.isDir ? (
                              <Folder className="sftp-icon is-dir" aria-hidden="true" />
                            ) : (
                              <FileIcon className="sftp-icon" aria-hidden="true" />
                            )}
                            <span className="sftp-name-text">{entry.name}</span>
                          </span>
                        </td>
                        <td className="sftp-col-size">
                          {entry.isDir ? "—" : parsedSize > 0 ? formatBytes(parsedSize) : entry.size || "0 B"}
                        </td>
                        <td className="sftp-col-time">{entry.modified || "—"}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>

          <footer className="sftp-foot">
            <span>
              共 {remoteVisible.length} 项
              {selectedRemoteEntries.length > 0 ? ` · 已选 ${selectedRemoteEntries.length} 项` : ""}
            </span>
            <span className="sftp-foot-hint">右键下载 / 查看 / 新建 / 删除 · 双击查看</span>
          </footer>
        </section>
      </div>

      {/* ── 按需展开的传输记录抽屉（默认收起，不侵占浏览区高度） ─────── */}
      {historyOpen ? (
        <div className="sftp-history-drawer">
          <TransferHistory history={transfer.history} />
        </div>
      ) : null}

      {/* ── 底部 32px 紧凑状态栏 ─────────────────────────────────────── */}
      <footer className="sftp-statusbar">
        {activeProgress ? (
          <div className="sftp-status-progress" role="status" aria-live="polite">
            <div className="sftp-progress-track">
              <div
                className={`sftp-progress-fill${activeProgress.failed ? " is-failed" : ""}`}
                style={{ width: `${activeProgress.percent}%` }}
              />
            </div>
            <span className="sftp-progress-text">{activeProgress.label}</span>
            {transfer.canCancel ? (
              <Button
                variant="danger-soft"
                size="sm"
                type="button"
                className="h-5 shrink-0 px-2 text-[11px]"
                onClick={transfer.cancelTransfer}
                title="取消当前文件传输并清理未派发分块"
              >
                取消
              </Button>
            ) : null}
          </div>
        ) : (
          <span className="sftp-status-hint">
            左栏右键可上传到远端；右栏右键可下载、查看内容、新建目录、重命名、删除（支持 Ctrl / Shift 多选）
          </span>
        )}
        <Button
          variant={historyOpen ? "soft" : "ghost"}
          size="sm"
          type="button"
          className="ml-auto h-6 shrink-0 gap-1 px-2 text-[11px]"
          onClick={() => setHistoryOpen((prev) => !prev)}
        >
          <History className="size-3" />
          传输记录{historyCount > 0 ? ` (${historyCount})` : ""}
        </Button>
      </footer>

      <SftpContextMenu menu={menu} onClose={() => setMenu(null)} />

      <AgentFileDialogs
        actions={dialogActions}
        selected={dialogPrimary}
        selectedItems={dialogTargets}
        mode={dialog}
        onClose={() => setDialog(null)}
      />
    </div>
  );
}
