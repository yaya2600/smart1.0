//! SFTP 适配器：把 useLocalPane / useSftp controller / useSftpTransfer 与
//! SftpDialogs 组装成统一双栏视图所需的模型。
//!
//! 这里保留 SSH 文件页原有的行为口径：主目录来自 `sftp_pwd`、文件动作是
//! 「在线编辑」、右键额外提供「新建文件」、状态条额外展示分块读写进度。

import { useEffect, useMemo, useState } from "react";

import { formatBytes } from "../../../lib/payloadFormat.ts";
import type { SftpEntry } from "../../../lib/sftpApi.ts";
import { SFTP_ENTRY_VIEW } from "../../files/unified/entryView.ts";
import type {
  ActiveProgress,
  DialogRequest,
  FileDialogMode,
  LocalPaneModel,
  RemotePaneModel,
  UnifiedBrowserAdapter,
} from "../../files/unified/types.ts";
import type { LocalEntry } from "../../files/types.ts";
import { useLocalPane } from "../../files/useLocalPane.ts";
import { SftpDialogs, type SftpDialogMode } from "./SftpDialogs.tsx";
import type { SftpController } from "./useSftp.ts";
import { useSftpTransfer } from "./useSftpTransfer.ts";

/** 进度百分比满值。 */
const PERCENT_FULL = 100;

/** 统一视图始终显式传入待传输条目，这里给传输 hook 稳定空数组占位。 */
const EMPTY_LOCAL_ENTRIES: LocalEntry[] = [];
const EMPTY_SFTP_ENTRIES: SftpEntry[] = [];

/** 把统一弹窗模式映射为 SFTP 弹窗模式；SFTP 不提供只读查看。 */
function toSftpDialogMode(mode: FileDialogMode): SftpDialogMode {
  if (mode === "mkdir" || mode === "mkfile" || mode === "rename" || mode === "delete" || mode === "edit") {
    return mode;
  }
  return null;
}

/** 组装 SFTP 适配器的入参。 */
export interface SftpAdapterOptions {
  /** 后端 SSH/SFTP 会话 id。 */
  sessionId: number;
  /** `useSftp` 返回的目录与编辑控制器。 */
  controller: SftpController;
}

/** 构造 SFTP 适配器：本地栏复用 useLocalPane，远端栏由 controller 驱动。 */
export function useSftpAdapter({
  sessionId,
  controller,
}: SftpAdapterOptions): UnifiedBrowserAdapter<SftpEntry> {
  const localPane = useLocalPane();
  const [remotePathInput, setRemotePathInput] = useState(controller.path);

  // 远端目录切换后把输入框同步为新路径（与旧 SftpBrowser 的 effect 一致）。
  useEffect(() => {
    setRemotePathInput(controller.path);
  }, [controller.path]);

  const localDir = localPane.listing?.path ?? "";
  const remoteDir = controller.path;

  const transfer = useSftpTransfer({
    sessionId,
    localDir,
    remoteDir,
    uploadEntries: EMPTY_LOCAL_ENTRIES,
    downloadEntries: EMPTY_SFTP_ENTRIES,
    remoteLoading: controller.loading,
    reloadRemote: controller.refresh,
    reloadLocal: localPane.load,
  });

  // ── 底部状态条进度计算（上传 / 下载 / 分块读写） ───────────────────────────
  const activeProgress = useMemo<ActiveProgress | null>(() => {
    if (transfer.busy === "upload" && transfer.uploadPercent !== null) {
      return {
        label: `上传中 ${transfer.uploadPercent}%${transfer.uploadLabel ? ` · ${transfer.uploadLabel}` : ""}`,
        percent: transfer.uploadPercent,
        failed: false,
      };
    }
    if (transfer.busy === "download" && transfer.progress) {
      const p = transfer.progress;
      return {
        label: `下载中 ${p.percent}% · ${formatBytes(p.transferredBytes)} / ${formatBytes(p.totalBytes)}`,
        percent: p.totalBytes > 0 ? p.percent : PERCENT_FULL,
        failed: p.failed,
      };
    }
    if (controller.progress) {
      const { done, total } = controller.progress;
      const percent =
        total > 0 ? Math.min(PERCENT_FULL, Math.round((done / total) * PERCENT_FULL)) : PERCENT_FULL;
      return {
        label: `读写中 ${percent}% · ${formatBytes(done)} / ${formatBytes(total)}`,
        percent,
        failed: false,
      };
    }
    return null;
  }, [controller.progress, transfer.busy, transfer.progress, transfer.uploadLabel, transfer.uploadPercent]);

  const local: LocalPaneModel = {
    entries: localPane.entries,
    listing: localPane.listing,
    loading: localPane.loading,
    error: localPane.error,
    pathInput: localPane.pathInput,
    setPathInput: localPane.setPathInput,
    load: localPane.load,
    retry: () => localPane.load(localPane.pathInput.trim() || undefined),
  };

  const remote: RemotePaneModel<SftpEntry> = {
    entries: controller.entries,
    loading: controller.loading,
    error: controller.error,
    loadFailed: Boolean(controller.error),
    dir: remoteDir,
    ready: true,
    unavailableText: null,
    pathInput: remotePathInput,
    setPathInput: setRemotePathInput,
    submitPath: () => void controller.refresh(remotePathInput.trim() || "/"),
    refresh: () => void controller.refresh(),
    retry: () => void controller.refresh(),
    canGoUp: controller.path !== "/",
    goUp: controller.goUp,
    enter: controller.enter,
    homeDir: controller.homeDir,
    goHome: controller.goHome,
    homeAriaLabel: "回到远端主目录",
    homeButtonTitle: `回到主目录 (${controller.homeDir})`,
    homeMenuLabel: `回到主目录 (${controller.homeDir})`,
    emptyText: "当前目录为空（右键可新建文件、新建目录或刷新）",
    errorEmptyText: null,
    filterEmptyText: "没有匹配的远端文件",
    onEntrySelected: controller.select,
    view: SFTP_ENTRY_VIEW,
    fileAction: { mode: "edit", disabled: false },
    menu: {
      canCreateFile: true,
      createDirDisabled: false,
      renameDisabled: false,
      deleteDisabled: false,
      refreshDisabled: false,
      downloadBlocked: false,
      uploadBlocked: false,
    },
    uploadTargetLabel: controller.path,
    footerHint: "右键下载 / 编辑 / 新建 / 删除 · 双击编辑",
    statusHint:
      "左栏右键可上传到远端；右栏右键可下载、在线编辑、新建、重命名、删除（支持 Ctrl / Shift 多选）",
    selectionScopeKey: `${sessionId}\u0000${remoteDir}`,
  };

  const renderDialogs = (request: DialogRequest<SftpEntry> | null, onClose: () => void) => (
    <SftpDialogs
      controller={controller}
      selected={request?.primary ?? null}
      selectedItems={request?.targets ?? []}
      mode={request ? toSftpDialogMode(request.mode) : null}
      onClose={onClose}
    />
  );

  return {
    rootLabel: "SSH 文件管理",
    local,
    remote,
    transfer: {
      busy: transfer.busy,
      progress: activeProgress,
      canCancel: false,
      cancel: () => {},
      upload: (entries) => void transfer.upload([...entries]),
      download: (entries) => void transfer.download([...entries]),
      history: transfer.history,
    },
    renderDialogs,
  };
}
