//! 统一双栏文件浏览视图：本地栏 + 远端栏 + 右键菜单 + 快捷键 + 传输状态条。
//!
//! 视图只消费 `UnifiedBrowserAdapter`，不直接触碰 Agent FS / SFTP / Tauri 命令；
//! 两端差异全部由适配器显式注入。列表、工具栏、空状态、右键菜单与底部状态条
//! 只维护一套 DOM 与统一全局样式（`src/index.css`），避免两套页面各写一份导致样式漂移。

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
  ArrowUp,
  Copy,
  Download,
  Eye,
  FileCode2,
  FilePlus2,
  FolderOpen,
  FolderPlus,
  History,
  Home,
  Pencil,
  RefreshCw,
  Trash2,
  Upload,
} from "lucide-react";

import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import { useToast } from "../../../components/ui/toast";
import { applySelectionClick } from "../../../lib/transferSelection.ts";
import {
  SftpContextMenu,
  type ContextMenuEntry,
  type ContextMenuState,
} from "../../remote/sftp/SftpContextMenu";
import type { LocalEntry } from "../types.ts";
import { TransferHistory } from "../TransferHistory.tsx";
import { BrowserTable } from "./BrowserTable.tsx";
import { writeClipboardText } from "../../../lib/clipboard.ts";
import { LOCAL_ENTRY_VIEW } from "./entryView.ts";
import { nextSortState, sortAndFilter } from "./sortEntries.ts";
import type {
  BrowserEntry,
  DialogRequest,
  FileDialogMode,
  SortKey,
  SortState,
  UnifiedBrowserAdapter,
} from "./types.ts";

import { Card } from "../../../components/ui/card";
import { EmptyState } from "../../../components/ui/empty-state";
import { IconFolder, IconInbox, IconRefresh } from "../../../components/icons";
/** 初始排序状态：按名称升序（与旧两套视图一致）。 */
const INITIAL_SORT: SortState = { key: "name", dir: "asc" };

/** 统一双栏视图入参。 */
export interface UnifiedFileBrowserProps<TEntry extends BrowserEntry> {
  /** 远端后端适配器（Agent FS / SFTP）。 */
  adapter: UnifiedBrowserAdapter<TEntry>;
  /** 当前视图是否可见；隐藏时不上报选中文件到 AI 上下文。 */
  active: boolean;
}

/** 统一双栏文件浏览视图。 */
export function UnifiedFileBrowser<TEntry extends BrowserEntry>({
  adapter,
  active,
}: UnifiedFileBrowserProps<TEntry>) {
  const toast = useToast();
  const { local, remote, transfer } = adapter;
  const remoteView = remote.view;
  const localDir = local.listing?.path ?? "";

  // ── 筛选、排序、多选与交互态（Agent FS / SFTP 共用一套状态） ─────────────────
  const [localFilter, setLocalFilter] = useState("");
  const [localSort, setLocalSort] = useState<SortState>(() => ({ ...INITIAL_SORT }));
  const [localSelected, setLocalSelected] = useState<ReadonlySet<string>>(new Set());
  const [localAnchor, setLocalAnchor] = useState<string | null>(null);

  const [remoteFilter, setRemoteFilter] = useState("");
  const [remoteSort, setRemoteSort] = useState<SortState>(() => ({ ...INITIAL_SORT }));
  const [remoteSelected, setRemoteSelected] = useState<ReadonlySet<string>>(new Set());
  const [remoteAnchor, setRemoteAnchor] = useState<string | null>(null);

  const [dialog, setDialog] = useState<DialogRequest<TEntry> | null>(null);
  const [menu, setMenu] = useState<ContextMenuState | null>(null);
  const [historyOpen, setHistoryOpen] = useState(false);

  // 切换目录时清空旧选区，避免跨目录残留误操作。
  useEffect(() => {
    setLocalSelected(new Set());
    setLocalAnchor(null);
  }, [localDir]);

  useEffect(() => {
    setRemoteSelected(new Set());
    setRemoteAnchor(null);
  }, [remote.selectionScopeKey]);

  // 刷新目录后剔除已不存在的远端选中项。
  useEffect(() => {
    const valid = new Set(remote.entries.map((entry) => remoteView.key(entry)));
    setRemoteSelected((prev) => {
      const next = new Set<string>();
      for (const key of prev) {
        if (valid.has(key)) next.add(key);
      }
      return next.size === prev.size ? prev : next;
    });
  }, [remote.entries, remoteView]);

  const localVisible = useMemo(
    () => sortAndFilter(local.entries, LOCAL_ENTRY_VIEW, localFilter, localSort.key, localSort.dir),
    [local.entries, localFilter, localSort.dir, localSort.key],
  );

  const remoteVisible = useMemo(
    () => sortAndFilter(remote.entries, remoteView, remoteFilter, remoteSort.key, remoteSort.dir),
    [remote.entries, remoteFilter, remoteSort.dir, remoteSort.key, remoteView],
  );

  const selectedLocalEntries = useMemo(
    () => localVisible.filter((entry) => localSelected.has(LOCAL_ENTRY_VIEW.key(entry))),
    [localSelected, localVisible],
  );
  const selectedLocalFiles = useMemo(
    () => selectedLocalEntries.filter((entry) => !entry.isDir),
    [selectedLocalEntries],
  );

  const selectedRemoteEntries = useMemo(
    () => remoteVisible.filter((entry) => remoteSelected.has(remoteView.key(entry))),
    [remoteSelected, remoteVisible, remoteView],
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
          path: remoteView.path(selectedRemoteFiles[0]),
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

  // ── 辅助操作 ─────────────────────────────────────────────────────────────────
  const handleCopyPath = useCallback(
    async (value: string) => {
      const ok = await writeClipboardText(value);
      toast(ok ? `已复制路径：${value}` : "复制路径失败", ok ? "info" : "error");
    },
    [toast],
  );

  const openDialog = useCallback(
    (mode: FileDialogMode, primary: TEntry | null = null, targets: TEntry[] = []) => {
      setDialog({ mode, primary, targets });
    },
    [],
  );

  const closeDialog = useCallback(() => setDialog(null), []);

  const toggleLocalSort = (key: SortKey) => setLocalSort((prev) => nextSortState(prev, key));
  const toggleRemoteSort = (key: SortKey) => setRemoteSort((prev) => nextSortState(prev, key));

  // ── 本地栏交互 ───────────────────────────────────────────────────────────────
  const handleLocalRowClick = (entry: LocalEntry, event: MouseEvent<HTMLTableRowElement>) => {
    const result = applySelectionClick({
      selected: localSelected,
      visibleKeys: localVisible.map((item) => LOCAL_ENTRY_VIEW.key(item)),
      anchorKey: localAnchor,
      click: {
        key: LOCAL_ENTRY_VIEW.key(entry),
        ctrl: event.ctrlKey || event.metaKey,
        shift: event.shiftKey,
      },
    });
    setLocalSelected(result.selected);
    setLocalAnchor(result.anchorKey);
  };

  const handleLocalContextMenu = (event: MouseEvent<HTMLElement>, entry: LocalEntry | null) => {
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
          onSelect: () => local.load(entry.path),
        });
      }
      if (effectiveFiles.length > 0) {
        items.push({
          kind: "item",
          id: "local-upload",
          label:
            effectiveFiles.length === 1
              ? `上传到远端 (${remote.uploadTargetLabel})`
              : `上传 ${effectiveFiles.length} 个文件到远端`,
          icon: <Upload className="size-3.5" />,
          disabled: transfer.busy !== null || remote.loading || remote.menu.uploadBlocked,
          onSelect: () => transfer.upload(effectiveFiles),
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
      onSelect: () => local.load(localDir || undefined),
    });
    if (local.listing?.parent) {
      const parent = local.listing.parent;
      items.push({
        kind: "item",
        id: "local-up",
        label: "返回上级目录",
        icon: <ArrowUp className="size-3.5" />,
        onSelect: () => local.load(parent),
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

  const handleLocalKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "F5") {
      event.preventDefault();
      local.load(localDir || undefined);
    } else if (event.key === "Backspace" && local.listing?.parent) {
      event.preventDefault();
      local.load(local.listing.parent);
    }
  };

  // ── 远端栏交互 ───────────────────────────────────────────────────────────────
  const handleRemoteRowClick = (entry: TEntry, event: MouseEvent<HTMLTableRowElement>) => {
    const result = applySelectionClick({
      selected: remoteSelected,
      visibleKeys: remoteVisible.map((item) => remoteView.key(item)),
      anchorKey: remoteAnchor,
      click: {
        key: remoteView.key(entry),
        ctrl: event.ctrlKey || event.metaKey,
        shift: event.shiftKey,
      },
    });
    setRemoteSelected(result.selected);
    setRemoteAnchor(result.anchorKey);
    remote.onEntrySelected?.(entry);
  };

  const handleRemoteContextMenu = (event: MouseEvent<HTMLElement>, entry: TEntry | null) => {
    event.preventDefault();
    event.stopPropagation();

    let effectiveEntries = selectedRemoteEntries;
    if (entry) {
      const entryKey = remoteView.key(entry);
      if (!remoteSelected.has(entryKey)) {
        setRemoteSelected(new Set([entryKey]));
        setRemoteAnchor(entryKey);
        remote.onEntrySelected?.(entry);
        effectiveEntries = [entry];
      }
    }
    const effectiveFiles = effectiveEntries.filter((item) => !item.isDir);
    const items: ContextMenuEntry[] = [];

    if (entry) {
      const entryPath = remoteView.path(entry);
      if (entry.isDir && effectiveEntries.length === 1) {
        items.push({
          kind: "item",
          id: "remote-open",
          label: "进入目录",
          icon: <FolderOpen className="size-3.5" />,
          onSelect: () => remote.enter(entry),
        });
      }
      if (effectiveFiles.length > 0) {
        items.push({
          kind: "item",
          id: "remote-download",
          label:
            effectiveFiles.length === 1 ? "下载到本地当前目录" : `下载 ${effectiveFiles.length} 个文件到本地`,
          icon: <Download className="size-3.5" />,
          disabled: transfer.busy !== null || !localDir || remote.menu.downloadBlocked,
          onSelect: () => transfer.download(effectiveFiles),
        });
      }
      if (!entry.isDir && effectiveEntries.length === 1) {
        const fileMode = remote.fileAction.mode;
        items.push({
          kind: "item",
          id: fileMode === "view" ? "remote-view" : "remote-edit",
          label: fileMode === "view" ? "查看内容" : "在线编辑",
          icon: fileMode === "view" ? <Eye className="size-3.5" /> : <FileCode2 className="size-3.5" />,
          disabled: remote.fileAction.disabled,
          onSelect: () => openDialog(fileMode, entry),
        });
      }
      if (effectiveEntries.length === 1) {
        items.push({
          kind: "item",
          id: "remote-rename",
          label: "重命名",
          icon: <Pencil className="size-3.5" />,
          shortcut: "F2",
          disabled: remote.menu.renameDisabled,
          onSelect: () => openDialog("rename", entry),
        });
      }
      items.push({
        kind: "item",
        id: "remote-copy-path",
        label: "复制远端路径",
        icon: <Copy className="size-3.5" />,
        onSelect: () => void handleCopyPath(entryPath),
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
        disabled: remote.menu.deleteDisabled,
        onSelect: () => openDialog("delete", entry, effectiveEntries),
      });
      items.push({ kind: "separator", id: "remote-sep-2" });
    }

    if (remote.menu.canCreateFile) {
      items.push({
        kind: "item",
        id: "remote-mkfile",
        label: "新建文件",
        icon: <FilePlus2 className="size-3.5" />,
        onSelect: () => openDialog("mkfile"),
      });
    }
    items.push({
      kind: "item",
      id: "remote-mkdir",
      label: "新建目录",
      icon: <FolderPlus className="size-3.5" />,
      disabled: remote.menu.createDirDisabled,
      onSelect: () => openDialog("mkdir"),
    });
    items.push({ kind: "separator", id: "remote-sep-3" });
    items.push({
      kind: "item",
      id: "remote-refresh",
      label: "刷新远端目录",
      icon: <RefreshCw className="size-3.5" />,
      shortcut: "F5",
      disabled: remote.menu.refreshDisabled,
      onSelect: () => remote.refresh(),
    });
    if (remote.canGoUp) {
      items.push({
        kind: "item",
        id: "remote-up",
        label: "返回上级目录",
        icon: <ArrowUp className="size-3.5" />,
        onSelect: () => remote.goUp(),
      });
    }
    if (remote.dir && remote.homeDir && remote.dir !== remote.homeDir) {
      items.push({
        kind: "item",
        id: "remote-home",
        label: remote.homeMenuLabel,
        icon: <Home className="size-3.5" />,
        onSelect: () => remote.goHome(),
      });
    }
    if (!entry && remote.dir) {
      items.push({
        kind: "item",
        id: "remote-copy-dir",
        label: "复制当前目录路径",
        icon: <Copy className="size-3.5" />,
        onSelect: () => void handleCopyPath(remote.dir),
      });
    }

    setMenu({ x: event.clientX, y: event.clientY, items });
  };

  const handleRemoteKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "F5") {
      event.preventDefault();
      remote.refresh();
    } else if (event.key === "F2" && selectedRemoteEntries.length === 1) {
      event.preventDefault();
      openDialog("rename", selectedRemoteEntries[0]);
    } else if (event.key === "Delete" && selectedRemoteEntries.length > 0) {
      event.preventDefault();
      openDialog("delete", selectedRemoteEntries[0], selectedRemoteEntries);
    } else if (event.key === "Backspace" && remote.canGoUp) {
      event.preventDefault();
      remote.goUp();
    }
  };

  const handleLocalPathSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    local.load(local.pathInput.trim() || undefined);
  };

  const handleRemotePathSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    remote.submitPath();
  };

  const historyCount = transfer.history.records.length;

  return (
    <div className="sftp-shell" aria-label={adapter.rootLabel}>
      <div className="sftp-dual">
        {/* ── 左栏：本地文件 ─────────────────────────────────────────── */}
        <Card as="section" className="sftp-pane" aria-label="本地文件">
          <header className="sftp-bar">
            <span className="sftp-badge">本地</span>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!local.listing?.parent || local.loading}
              onClick={() => local.listing?.parent && local.load(local.listing.parent)}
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
              disabled={local.loading}
              onClick={() => local.load(localDir || undefined)}
              title="刷新本地目录"
              aria-label="刷新本地目录"
            >
              <RefreshCw className={local.loading ? "size-3.5 animate-spin" : "size-3.5"} />
            </Button>
            <form className="min-w-0 flex-1" onSubmit={handleLocalPathSubmit}>
              <Input
                className="h-7 w-full font-mono text-xs"
                value={local.pathInput}
                onChange={(event) => local.setPathInput(event.target.value)}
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

          {local.error ? (
            <div className="sftp-banner" role="alert">
              <span className="min-w-0 flex-1 truncate" title={local.error}>
                {local.error}
              </span>
              <Button variant="soft" size="sm" type="button" onClick={local.retry}>
                重试
              </Button>
            </div>
          ) : null}

          <div
            className="sftp-scroll"
            tabIndex={0}
            onContextMenu={(event) => handleLocalContextMenu(event, null)}
            onKeyDown={handleLocalKeyDown}
          >
            {local.loading && !local.listing ? (
              <EmptyState
                compact
                icon={<IconRefresh className="i-16 animate-spin" />}
                title="正在读取本地目录…"
              />
            ) : localVisible.length === 0 ? (
              <EmptyState
                compact
                icon={<IconFolder className="i-16" />}
                title={localFilter.trim() ? "没有匹配的本地文件" : "当前目录为空"}
                description={localFilter.trim() ? undefined : "右键可刷新或返回上级"}
              />
            ) : (
              <BrowserTable
                entries={localVisible}
                view={LOCAL_ENTRY_VIEW}
                selected={localSelected}
                sort={localSort}
                onToggleSort={toggleLocalSort}
                onRowClick={handleLocalRowClick}
                onRowDoubleClick={(entry) => {
                  if (entry.isDir) local.load(entry.path);
                }}
                onRowContextMenu={(entry, event) => handleLocalContextMenu(event, entry)}
              />
            )}
          </div>

          <footer className="sftp-foot">
            <span>
              共 {localVisible.length} 项
              {selectedLocalEntries.length > 0 ? ` · 已选 ${selectedLocalEntries.length} 项` : ""}
            </span>
            <span className="sftp-foot-hint">右键上传 / 打开</span>
          </footer>
        </Card>

        {/* ── 右栏：远端文件（Agent FS 或 SFTP，由适配器决定） ─────────── */}
        <Card as="section" className="sftp-pane" aria-label="远端文件">
          <header className="sftp-bar">
            <span className="sftp-badge is-remote">远端</span>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!remote.canGoUp || remote.loading}
              onClick={remote.goUp}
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
              disabled={!remote.ready || remote.loading}
              onClick={remote.goHome}
              title={remote.homeButtonTitle}
              aria-label={remote.homeAriaLabel}
            >
              <Home className="size-3.5" />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              className="size-7 shrink-0"
              disabled={!remote.ready || remote.loading}
              onClick={remote.refresh}
              title="刷新远端目录"
              aria-label="刷新远端目录"
            >
              <RefreshCw className={remote.loading ? "size-3.5 animate-spin" : "size-3.5"} />
            </Button>
            <form className="min-w-0 flex-1" onSubmit={handleRemotePathSubmit}>
              <Input
                className="h-7 w-full font-mono text-xs"
                value={remote.pathInput}
                onChange={(event) => remote.setPathInput(event.target.value)}
                placeholder="输入远端路径后回车…"
                aria-label="远端目录路径"
                spellCheck={false}
                disabled={!remote.ready}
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

          {remote.error ? (
            <div className="sftp-banner" role="alert">
              <span className="min-w-0 flex-1 truncate" title={remote.error}>
                {remote.error}
              </span>
              <Button variant="soft" size="sm" type="button" onClick={remote.retry}>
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
            {remote.unavailableText ? (
              <EmptyState compact icon={<IconInbox className="i-16" />} title={remote.unavailableText} />
            ) : remote.loading && remote.entries.length === 0 ? (
              <EmptyState
                compact
                icon={<IconRefresh className="i-16 animate-spin" />}
                title="正在读取远端目录…"
              />
            ) : remoteVisible.length === 0 ? (
              <EmptyState
                compact
                icon={<IconInbox className="i-16" />}
                title={
                  remoteFilter.trim()
                    ? remote.filterEmptyText
                    : remote.loadFailed && remote.errorEmptyText
                      ? remote.errorEmptyText
                      : remote.emptyText
                }
              />
            ) : (
              <BrowserTable
                entries={remoteVisible}
                view={remoteView}
                selected={remoteSelected}
                sort={remoteSort}
                onToggleSort={toggleRemoteSort}
                onRowClick={handleRemoteRowClick}
                onRowDoubleClick={(entry) => {
                  if (entry.isDir) {
                    remote.enter(entry);
                  } else {
                    openDialog(remote.fileAction.mode, entry);
                  }
                }}
                onRowContextMenu={(entry, event) => handleRemoteContextMenu(event, entry)}
              />
            )}
          </div>

          <footer className="sftp-foot">
            <span>
              共 {remoteVisible.length} 项
              {selectedRemoteEntries.length > 0 ? ` · 已选 ${selectedRemoteEntries.length} 项` : ""}
            </span>
            <span className="sftp-foot-hint">{remote.footerHint}</span>
          </footer>
        </Card>
      </div>

      {/* ── 按需展开的传输记录抽屉（默认收起，不侵占浏览区高度） ─────── */}
      {historyOpen ? (
        <div className="sftp-history-drawer">
          <TransferHistory history={transfer.history} />
        </div>
      ) : null}

      {/* ── 底部 32px 紧凑状态栏 ─────────────────────────────────────── */}
      <footer className="sftp-statusbar">
        {transfer.progress ? (
          <div className="sftp-status-progress" role="status" aria-live="polite">
            <div className="sftp-progress-track">
              <div
                className={`sftp-progress-fill${transfer.progress.failed ? " is-failed" : ""}`}
                style={{ width: `${transfer.progress.percent}%` }}
              />
            </div>
            <span className="sftp-progress-text">{transfer.progress.label}</span>
            {transfer.canCancel ? (
              <Button
                variant="danger-soft"
                size="sm"
                type="button"
                className="h-5 shrink-0 px-2 text-[11px]"
                onClick={transfer.cancel}
                title="取消当前文件传输并清理未派发分块"
              >
                取消
              </Button>
            ) : null}
          </div>
        ) : (
          <span className="sftp-status-hint">{remote.statusHint}</span>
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

      {adapter.renderDialogs(dialog, closeDialog)}
    </div>
  );
}
