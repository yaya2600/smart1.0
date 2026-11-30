//! 文件浏览主视图（工作台 Agent 二级页签）：本地/远端双栏 + 传输条 + 历史。
//!
//! 这一层只做装配：两侧目录状态来自各自的 hook，传输编排来自
//! `useFileTransfer`；组件本身不直接调用任何命令，便于单测替换数据源。

import { useEffect, useMemo } from "react";

import { IconFolder } from "../../components/icons.tsx";
import { useSessions } from "../../lib/useSessions.ts";
import { LocalPane } from "./LocalPane.tsx";
import { RemotePane } from "./RemotePane.tsx";
import { TransferBar } from "./TransferBar.tsx";
import { TransferHistory } from "./TransferHistory.tsx";
import { useFileTransfer } from "./useFileTransfer.ts";
import { useLocalPane } from "./useLocalPane.ts";
import { useRemotePane } from "./useRemotePane.ts";

/** 主视图入参。 */
export interface FileBrowserProps {
  /** 目标 agent id（由工作台一级标签固定）。 */
  agentId: string;
  /** 工作台内是否当前可见；隐藏时不上报选中文件到 AI 上下文（W17）。 */
  active?: boolean;
}

/** 文件浏览主视图。 */
export function FileBrowser({ agentId, active = true }: FileBrowserProps) {
  const { sessions, error: sessionsError } = useSessions();
  const remoteOs = useMemo(() => sessions.find((row) => row.id === agentId)?.os ?? "", [agentId, sessions]);

  const localPane = useLocalPane();
  const remotePane = useRemotePane({ agentId, remoteOs });

  // 上传落到远端当前目录，下载落到本地当前目录；两侧都取「已生效」的路径。
  const localDir = localPane.listing?.path ?? "";
  const remoteDir = remotePane.listing?.path?.trim() || remotePane.pathInput.trim();
  const uploadEntries = localPane.files.filter((entry) => localPane.selected.has(entry.path));
  const downloadEntries = remotePane.files.filter((entry) => remotePane.selected.has(entry.name));

  // 文件页 → AI 上下文：把「当前唯一选中的文件」上报给右侧面板。
  // 两侧都是多选，只有恰好选中一个文件时才算明确的当前文件；
  // 远端优先（远程目标上的文件更可能是分析对象），远端没有再看本地。
  const selectedRemoteFiles = remotePane.files.filter((entry) => remotePane.selected.has(entry.name));
  const selectedLocalFiles = localPane.files.filter((entry) => localPane.selected.has(entry.path));
  const contextFile =
    selectedRemoteFiles.length === 1
      ? {
          label: selectedRemoteFiles[0].name,
          path: remoteDir
            ? `${remoteDir.replace(/[\\/]+$/, "")}/${selectedRemoteFiles[0].name}`
            : selectedRemoteFiles[0].name,
        }
      : selectedLocalFiles.length === 1
        ? { label: selectedLocalFiles[0].name, path: selectedLocalFiles[0].path }
        : null;

  useEffect(() => {
    // 隐藏标签绝不抢改 AI 副驾驶的选中文件上下文（W17）。
    if (!active || !contextFile) return;
    // detail 形状以 AiPanel/context.ts 的接收端为准：{ kind, label, payload? }；
    // 只有 kind 取 "file" 才会落到「选中文件」那一格。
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
    uploadEntries,
    downloadEntries,
    remoteLoading: remotePane.loading,
    reloadRemote: remotePane.load,
    reloadLocal: localPane.load,
  });

  return (
    <section className="panel files-panel is-embedded" aria-label="文件传输">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconFolder className="i-14" /> 文件传输
          </span>
          {sessionsError ? (
            <span className="term-badge is-warn" title={sessionsError}>
              会话同步失败
            </span>
          ) : null}
        </div>
      </div>

      <div className="files-split">
        <LocalPane pane={localPane} />
        <RemotePane pane={remotePane} agentId={agentId} />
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
    </section>
  );
}
