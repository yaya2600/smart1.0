//! 文件浏览主视图：目标会话选择 + 本地/远端双栏 + 传输条 + 历史。
//!
//! 这一层只做装配：两侧目录状态来自各自的 hook，传输编排来自
//! `useFileTransfer`；组件本身不直接调用任何命令，便于单测替换数据源。

import { useEffect, useMemo, useState } from "react";
import { Button } from "../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { useNavigate } from "react-router-dom";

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
  /** 是否内嵌在工作台：隐藏「返回会话」与目标下拉。 */
  embedded?: boolean;
  /** 固定目标：内嵌工作台时由一级标签决定，不再自动挑人。 */
  fixedAgentId?: string;
  /** 从会话抽屉带入的目标 agent；为空时自动选第一个会话。 */
  initialAgentId?: string;
}

/** 文件浏览主视图。 */
export function FileBrowser({ embedded = false, fixedAgentId, initialAgentId }: FileBrowserProps) {
  const navigate = useNavigate();
  const { sessions, error: sessionsError } = useSessions();

  // ── 目标 agent 选择：与交互终端同一套自动补齐规则 ──────────────
  const [agentId, setAgentId] = useState(fixedAgentId ?? initialAgentId ?? "");
  const [agentTouched, setAgentTouched] = useState(false);
  const options = useMemo(
    () => sessions.map((row) => ({ id: row.id, label: row.host, os: row.os })),
    [sessions],
  );
  const remoteOs = useMemo(() => sessions.find((row) => row.id === agentId)?.os ?? "", [agentId, sessions]);

  // 用户手动选过会话后不再自动纠正，避免下拉框被同步事件弹回去。
  useEffect(() => {
    // 固定目标由工作台一级标签决定，页面不得再改选
    if (fixedAgentId) return;
    if (agentTouched) return;
    if (initialAgentId) {
      if (agentId !== initialAgentId) setAgentId(initialAgentId);
      return;
    }
    if (options.length === 0) return;
    if (agentId && options.some((option) => option.id === agentId)) return;
    setAgentId(options[0].id);
  }, [agentId, agentTouched, fixedAgentId, initialAgentId, options]);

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
    if (!contextFile) return;
    // detail 形状以 AiPanel/context.ts 的接收端为准：{ kind, label, payload? }；
    // 只有 kind 取 "file" 才会落到「选中文件」那一格。
    window.dispatchEvent(
      new CustomEvent("smartlink:ai-context", {
        detail: { kind: "file", label: contextFile.label, payload: { path: contextFile.path } },
      }),
    );
  }, [contextFile?.label, contextFile?.path]);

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
    <section
      className={embedded ? "panel files-panel is-embedded" : "panel files-panel"}
      aria-label="文件传输"
    >
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconFolder className="i-14" /> 文件传输
          </span>
          {fixedAgentId ? null : (
            <label className="term-agent-picker">
              <span className="term-agent-label">目标</span>
              <Select
                value={agentId || undefined}
                onValueChange={(value) => {
                  setAgentTouched(true);
                  setAgentId(value);
                }}
                disabled={options.length === 0 || transfer.busy !== null}
              >
                <SelectTrigger
                  className="h-6 max-w-[240px] border-0 bg-transparent px-1 text-[11.5px]"
                  aria-label="选择目标会话"
                >
                  <SelectValue placeholder="无可用会话" />
                </SelectTrigger>
                <SelectContent>
                  {options.map((option) => (
                    <SelectItem key={option.id} value={option.id}>
                      {option.label} ({option.id})
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </label>
          )}
          {sessionsError ? (
            <span className="term-badge is-warn" title={sessionsError}>
              会话同步失败
            </span>
          ) : null}
        </div>
        {embedded ? null : (
          <div className="panel-actions">
            <Button variant="soft" type="button" onClick={() => navigate("/")}>
              ← 返回会话
            </Button>
          </div>
        )}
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
