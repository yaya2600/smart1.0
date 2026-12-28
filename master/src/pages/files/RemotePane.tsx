//! Agent 远端栏视图（WP-4.2）：迁移复用统一 `RemoteFileExplorer`，保留路径跳转表单、多选与分页。
//!
//! 只接收 `useRemotePane` 的状态；命令下发与事件等待都在 hook 里，
//! 视图与 SFTP 共享同一套面包屑、排序表头与过滤交互。
import { useMemo, type FormEvent } from "react";
import { CheckSquare } from "lucide-react";
import { Input } from "../../components/ui/input";
import { Button } from "../../components/ui/button";
import { IconFolder } from "../../components/icons.tsx";
import { Pager } from "../../components/Pager.tsx";
import { RemoteFileExplorer } from "../../components/files/RemoteFileExplorer.tsx";
import type { RemoteFileEntry } from "../../lib/remoteFileExplorer.ts";
import { joinRemotePath, parentRemotePath } from "./remoteListing.ts";
import type { RemoteEntry } from "./types.ts";
import type { RemotePaneState } from "./useRemotePane.ts";

/** 远端栏入参：整份 hook 状态 + 当前会话 id。 */
export interface RemotePaneProps {
  /** 由 `useRemotePane` 产出的状态与动作。 */
  pane: RemotePaneState;
  /** 目标会话 id；空串表示未选择会话，表格显示占位文案。 */
  agentId: string;
}

/** 远端栏（复用统一 RemoteFileExplorer）。 */
export function RemotePane({ pane, agentId }: RemotePaneProps) {
  const {
    listing,
    loading,
    error,
    pathInput,
    setPathInput,
    entries,
    pageEntries,
    pager,
    selected,
    files,
    load,
    reload,
    toggleRow,
    toggleAll,
  } = pane;

  const currentPath = listing?.path ?? pathInput;
  const selectedOnPage = files.filter((entry) => selected.has(entry.name)).length;
  const allSelected = files.length > 0 && selectedOnPage === files.length;

  const explorerEntries = useMemo<RemoteFileEntry[]>(
    () =>
      pageEntries.map((entry: RemoteEntry) => ({
        id: entry.name,
        name: entry.name,
        path: joinRemotePath(currentPath, entry.name),
        isDir: entry.isDir,
        size: Number.parseInt(entry.size.replace(/,/g, ""), 10) || 0,
        sizeText: entry.size || undefined,
        modifiedText: entry.modified || undefined,
      })),
    [currentPath, pageEntries],
  );

  const entryMap = useMemo(
    () => new Map(pageEntries.map((entry) => [entry.name, entry] as const)),
    [pageEntries],
  );

  /** 路径表单提交：空输入回落到当前系统根目录。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    load(pathInput);
  };

  return (
    <section className="ui-card files-card" aria-label="远端文件">
      <header className="files-card-head">
        <span className="files-card-title">
          <IconFolder className="i-13" /> 远端
        </span>
        <span className="files-card-path mono" title={currentPath}>
          {currentPath || "未选择会话"}
        </span>
      </header>

      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
        <RemoteFileExplorer
          path={currentPath}
          entries={explorerEntries}
          loading={loading}
          selectedIds={selected}
          canGoUp={Boolean(agentId && currentPath)}
          error={error}
          onRefresh={reload}
          onGoUp={() => load(parentRemotePath(currentPath))}
          onNavigate={(nextPath) => load(nextPath)}
          onSelect={(entry) => {
            const raw = entryMap.get(entry.id);
            if (raw && !raw.isDir) toggleRow(raw);
          }}
          onOpen={(entry) => {
            if (entry.isDir) {
              load(joinRemotePath(currentPath, entry.name));
            }
          }}
          emptyText={!agentId ? "请选择目标会话" : error ? "目录读取失败" : "此目录为空"}
          toolbarActions={
            <>
              <form className="flex items-center gap-1" onSubmit={handleSubmit}>
                <Input
                  className="h-7 w-44 font-mono text-xs"
                  value={pathInput}
                  onChange={(event) => setPathInput(event.target.value)}
                  aria-label="远端目录路径"
                  placeholder="输入路径…"
                  spellCheck={false}
                  disabled={!agentId}
                />
                <Button variant="soft" size="sm" type="submit" disabled={!agentId || loading}>
                  前往
                </Button>
              </form>
              {files.length > 0 && (
                <Button
                  type="button"
                  size="sm"
                  variant={allSelected ? "soft" : "ghost"}
                  onClick={() => toggleAll()}
                  title="切换全选当前页文件（供下载）"
                >
                  <CheckSquare className="size-3.5" />
                  {allSelected ? `已选 ${selectedOnPage}` : "全选文件"}
                </Button>
              )}
            </>
          }
        />
      </div>

      <div className="files-card-foot">
        <Pager
          total={entries.length}
          limit={pager.limit}
          offset={pager.offset}
          disabled={!agentId || loading}
          onOffsetChange={pager.setOffset}
          onLimitChange={pager.setLimit}
        />
      </div>
    </section>
  );
}
