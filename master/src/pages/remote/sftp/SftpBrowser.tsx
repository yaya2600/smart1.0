// SFTP 双栏文件管理主视图：与 Agent `FileBrowser` 共享同一套本地/远端双栏 + 传输条 + 传输历史界面，
// 同时保留 SFTP 独有的新建目录、重命名、在线编辑与删除能力。
// 页面铁律：所有动作只经 Tauri command（sftpApi / localFsList），不出现 fetch / XHR / WebSocket。

import { useEffect, useMemo, useState, type FormEvent } from "react";
import { CheckSquare, File as FileIcon, Pencil, Plus, Trash2 } from "lucide-react";

import { RemoteFileExplorer } from "../../../components/files/RemoteFileExplorer";
import { IconFolder } from "../../../components/icons";
import { Pager } from "../../../components/Pager";
import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import type { RemoteFileEntry } from "../../../lib/remoteFileExplorer";
import { pruneSelection, toggleSelectAll } from "../../../lib/transferSelection";
import { useClientPager } from "../../../lib/useClientPager";
import { LocalPane } from "../../files/LocalPane.tsx";
import { TransferBar } from "../../files/TransferBar.tsx";
import { TransferHistory } from "../../files/TransferHistory.tsx";
import { useLocalPane } from "../../files/useLocalPane.ts";
import { SftpDialogs, type SftpDialogMode } from "./SftpDialogs";
import type { SftpController } from "./useSftp";
import { useSftpTransfer } from "./useSftpTransfer";

/** SFTP 双栏视图入参。 */
export interface SftpBrowserProps {
  /** 后端 SSH/SFTP 会话 id。 */
  sessionId: number;
  /** 当前标签是否可见；隐藏时不上报选中文件到 AI 上下文。 */
  active?: boolean;
  /** `useSftp` 返回的目录与编辑控制器。 */
  controller: SftpController;
}

/** SFTP 双栏文件管理主视图（与 Agent 文件管理同款双栏交互）。 */
export function SftpBrowser({ sessionId, active = true, controller }: SftpBrowserProps) {
  /** 弹窗模式：新建 / 重命名 / 删除 / 编辑同一时刻最多一个。 */
  const [dialog, setDialog] = useState<SftpDialogMode>(null);
  /** 远端路径跳转输入框文本，跟随实际目录同步更新。 */
  const [pathInput, setPathInput] = useState(controller.path);
  /** 当前页已选中的远端文件路径集合（供批量下载）。 */
  const [selectedDownload, setSelectedDownload] = useState<ReadonlySet<string>>(new Set());

  const localPane = useLocalPane();
  const pager = useClientPager(controller.entries);
  const pageEntries = pager.slice;

  useEffect(() => {
    setPathInput(controller.path);
    pager.reset();
  }, [controller.path, pager.reset]);

  // 翻页或刷新目录时裁剪已不存在的远端勾选，避免误下载不可见页里的旧文件。
  useEffect(() => {
    setSelectedDownload((previous) =>
      pruneSelection(
        previous,
        pageEntries.filter((entry) => !entry.isDir).map((entry) => entry.path),
      ),
    );
  }, [pageEntries]);

  const selected = controller.entries.find((entry) => entry.path === controller.selectedPath) ?? null;
  const pageFiles = useMemo(() => pageEntries.filter((entry) => !entry.isDir), [pageEntries]);
  const selectedOnPage = pageFiles.filter((entry) => selectedDownload.has(entry.path)).length;
  const allSelected = pageFiles.length > 0 && selectedOnPage === pageFiles.length;

  const explorerEntries = useMemo<RemoteFileEntry[]>(
    () =>
      pageEntries.map((entry) => ({
        id: entry.path,
        name: entry.name,
        path: entry.path,
        isDir: entry.isDir,
        size: entry.size,
        modifiedUnixMs: entry.modifiedUnixMs,
      })),
    [pageEntries],
  );

  // 高亮集合合并「批量下载多选的文件」与「当前点选的目录/文件」，让单选目录删除/重命名也有清晰视觉反馈。
  const selectedIds = useMemo(() => {
    const merged = new Set<string>(selectedDownload);
    if (controller.selectedPath) merged.add(controller.selectedPath);
    return merged;
  }, [controller.selectedPath, selectedDownload]);

  const entryMap = useMemo(
    () => new Map(pageEntries.map((entry) => [entry.path, entry] as const)),
    [pageEntries],
  );

  const localDir = localPane.listing?.path ?? "";
  const remoteDir = controller.path;
  const uploadEntries = localPane.files.filter((entry) => localPane.selected.has(entry.path));
  const downloadEntries = pageFiles.filter((entry) => selectedDownload.has(entry.path));

  // 单选唯一文件时同步上报给右侧 AI 副驾驶面板，与 Agent 文件管理行为保持一致。
  const selectedLocalFiles = localPane.files.filter((entry) => localPane.selected.has(entry.path));
  const contextFile =
    downloadEntries.length === 1
      ? { label: downloadEntries[0].name, path: downloadEntries[0].path }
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

  const transfer = useSftpTransfer({
    sessionId,
    localDir,
    remoteDir,
    uploadEntries,
    downloadEntries,
    remoteLoading: controller.loading,
    reloadRemote: controller.refresh,
    reloadLocal: localPane.load,
  });

  const handleSubmitPath = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const target = pathInput.trim() || "/";
    void controller.refresh(target);
  };

  const handleToggleAllFiles = () => {
    setSelectedDownload((previous) =>
      toggleSelectAll(
        previous,
        pageFiles.map((entry) => entry.path),
      ).selected,
    );
  };

  return (
    <section className="panel files-panel is-embedded" aria-label="文件传输">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconFolder className="i-14" /> 文件传输
          </span>
        </div>
      </div>

      <div className="files-split">
        <LocalPane pane={localPane} />

        <section className="files-card" aria-label="远端文件">
          <header className="files-card-head">
            <span className="files-card-title">
              <IconFolder className="i-13" /> 远端
            </span>
            <span className="files-card-path mono" title={controller.path}>
              {controller.path}
            </span>
          </header>

          <div className="min-h-0 flex-1 overflow-hidden">
            <RemoteFileExplorer
              path={controller.path}
              entries={explorerEntries}
              loading={controller.loading}
              selectedIds={selectedIds}
              canGoUp={controller.path !== "/"}
              onRefresh={() => void controller.refresh()}
              onGoUp={controller.goUp}
              onNavigate={(nextPath) => void controller.refresh(nextPath)}
              onSelect={(entry) => {
                const hit = entryMap.get(entry.id);
                if (!hit) return;
                controller.select(hit);
                if (!hit.isDir) {
                  setSelectedDownload((previous) => {
                    const next = new Set(previous);
                    if (next.has(hit.path)) next.delete(hit.path);
                    else next.add(hit.path);
                    return next;
                  });
                }
              }}
              onOpen={(entry) => {
                const hit = entryMap.get(entry.id);
                if (hit) controller.enter(hit);
              }}
              progress={controller.progress}
              toolbarActions={
                <>
                  <form className="flex items-center gap-1" onSubmit={handleSubmitPath}>
                    <Input
                      className="h-7 w-40 font-mono text-xs"
                      value={pathInput}
                      onChange={(event) => setPathInput(event.target.value)}
                      aria-label="远端目录路径"
                      placeholder="输入路径…"
                      spellCheck={false}
                    />
                    <Button variant="soft" size="sm" type="submit" disabled={controller.loading}>
                      前往
                    </Button>
                  </form>
                  {pageFiles.length > 0 && (
                    <Button
                      type="button"
                      size="sm"
                      variant={allSelected ? "soft" : "ghost"}
                      onClick={handleToggleAllFiles}
                      title="切换全选当前页文件（供下载）"
                    >
                      <CheckSquare className="size-3.5" />
                      {allSelected ? `已选 ${selectedOnPage}` : "全选文件"}
                    </Button>
                  )}
                  <Button size="sm" variant="ghost" onClick={() => setDialog("mkdir")}>
                    <Plus className="size-3.5" />
                    新建目录
                  </Button>
                  <Button size="sm" variant="ghost" onClick={() => setDialog("rename")} disabled={!selected}>
                    <Pencil className="size-3.5" />
                    重命名
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => setDialog("edit")}
                    disabled={!selected || selected.isDir}
                  >
                    <FileIcon className="size-3.5" />
                    编辑
                  </Button>
                  <Button
                    size="sm"
                    variant="danger-soft"
                    onClick={() => setDialog("delete")}
                    disabled={!selected}
                  >
                    <Trash2 className="size-3.5" />
                    删除
                  </Button>
                </>
              }
            />
          </div>

          <div className="files-card-foot">
            <Pager
              total={controller.entries.length}
              limit={pager.limit}
              offset={pager.offset}
              disabled={controller.loading}
              onOffsetChange={pager.setOffset}
              onLimitChange={pager.setLimit}
            />
          </div>
        </section>
      </div>

      <TransferBar
        busy={transfer.busy}
        canUpload={transfer.canUpload}
        canDownload={transfer.canDownload}
        uploadPercent={transfer.uploadPercent}
        uploadLabel={transfer.uploadLabel}
        progress={transfer.progress}
        onUpload={() => void transfer.upload()}
        onDownload={() => void transfer.download()}
      />

      <TransferHistory history={transfer.history} />

      <SftpDialogs
        controller={controller}
        selected={selected}
        mode={dialog}
        onClose={() => setDialog(null)}
      />
    </section>
  );
}
