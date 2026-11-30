// SFTP 文件浏览器适配器（WP-3.3）：复用统一 RemoteFileExplorer，挂接 SFTP 增删改与在线编辑弹窗。
// 所有远端动作经 SftpController（内部 CMD + call），本组件不出现 fetch / XHR / WebSocket。
import { useMemo, useState } from "react";
import { File as FileIcon, Pencil, Plus, Trash2, Upload } from "lucide-react";
import { Button } from "../../../components/ui/button";
import { RemoteFileExplorer } from "../../../components/files/RemoteFileExplorer";
import type { RemoteFileEntry } from "../../../lib/remoteFileExplorer";
import type { SftpController } from "./useSftp";
import { SftpDialogs, type SftpDialogMode } from "./SftpDialogs";

/**
 * SFTP 文件浏览器主体。
 * @param controller useSftp 返回的状态机；会话切换由上层重建组件负责
 */
export function SftpBrowser({ controller }: { controller: SftpController }) {
  /** 弹窗模式：新建 / 重命名 / 删除 / 编辑同一时刻最多一个。 */
  const [dialog, setDialog] = useState<SftpDialogMode>(null);

  const selected = controller.entries.find((entry) => entry.path === controller.selectedPath) ?? null;

  const explorerEntries = useMemo<RemoteFileEntry[]>(
    () =>
      controller.entries.map((entry) => ({
        id: entry.path,
        name: entry.name,
        path: entry.path,
        isDir: entry.isDir,
        size: entry.size,
        modifiedUnixMs: entry.modifiedUnixMs,
      })),
    [controller.entries],
  );

  const selectedIds = useMemo(
    () => (controller.selectedPath ? new Set<string>([controller.selectedPath]) : new Set<string>()),
    [controller.selectedPath],
  );

  const findSftpEntry = (entry: RemoteFileEntry) =>
    controller.entries.find((item) => item.path === entry.path) ?? null;

  return (
    <>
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
          const hit = findSftpEntry(entry);
          if (hit) controller.select(hit);
        }}
        onOpen={(entry) => {
          const hit = findSftpEntry(entry);
          if (hit) controller.enter(hit);
        }}
        progress={controller.progress}
        toolbarActions={
          <>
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
            <Button size="sm" variant="danger-soft" onClick={() => setDialog("delete")} disabled={!selected}>
              <Trash2 className="size-3.5" />
              删除
            </Button>
            <span className="sftp-upload-wrap" title="需安装 @tauri-apps/plugin-dialog 后才能选择本地文件">
              <Button size="sm" variant="ghost" disabled>
                <Upload className="size-3.5" />
                上传
              </Button>
            </span>
          </>
        }
      />
      <SftpDialogs
        controller={controller}
        selected={selected}
        mode={dialog}
        onClose={() => setDialog(null)}
      />
    </>
  );
}
