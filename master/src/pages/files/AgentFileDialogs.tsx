//! Agent 文件管理受控弹窗组：新建目录 / 重命名 / 删除确认（支持批量）/ 查看文本内容。
//!
//! 视觉与交互完全对齐 SSH SFTP 的 `SftpDialogs`：表单支持回车提交，迟到读取按序号作废。

import { useEffect, useRef, useState, type FormEvent } from "react";
import { Copy } from "lucide-react";

import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import type { RemoteEntry } from "./types";

/** 当前打开的弹窗模式；null 表示全部关闭。 */
export type AgentFileDialogMode = "mkdir" | "rename" | "delete" | "view" | null;

/** 查看内容弹窗状态。 */
interface ViewState {
  text: string;
  error: string | null;
  loading: boolean;
}

/** Agent 文件操作回调集合（由 FileBrowser 注入，弹窗不直接拼装命令）。 */
export interface AgentFileDialogActions {
  /** 当前远端目录路径。 */
  remoteDir: string;
  /** 新建目录；返回错误文案，成功返回 null。 */
  createDir: (name: string) => Promise<string | null>;
  /** 重命名条目；返回错误文案，成功返回 null。 */
  renameEntry: (entry: RemoteEntry, newName: string) => Promise<string | null>;
  /** 批量删除条目；返回错误文案，成功返回 null。 */
  removeEntries: (entries: readonly RemoteEntry[]) => Promise<string | null>;
  /** 读取远端文本内容；成功返回 ok + text，失败返回 reason。 */
  readText: (entry: RemoteEntry) => Promise<{ ok: true; text: string } | { ok: false; reason: string }>;
  /** 复制文本到剪贴板。 */
  onCopyText: (text: string) => Promise<void>;
}

/** Agent 文件管理受控弹窗组。 */
export function AgentFileDialogs({
  actions,
  selected,
  selectedItems,
  mode,
  onClose,
}: {
  actions: AgentFileDialogActions;
  selected: RemoteEntry | null;
  selectedItems: readonly RemoteEntry[];
  mode: AgentFileDialogMode;
  onClose: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [nameValue, setNameValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [view, setView] = useState<ViewState | null>(null);
  /** 读取序号：关窗后迟到的 cat 回执不能把内容写回弹窗。 */
  const viewSeq = useRef(0);
  const actionsRef = useRef(actions);
  actionsRef.current = actions;
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const selectedItemsRef = useRef(selectedItems);
  selectedItemsRef.current = selectedItems;

  useEffect(() => {
    setBusy(false);
    setError(null);
    const target = selectedRef.current;
    if (mode === "mkdir") {
      setNameValue("");
      setView(null);
      return;
    }
    if (mode === "rename") {
      setNameValue(target?.name ?? "");
      setView(null);
      return;
    }
    if (mode === "delete") {
      setView(null);
      return;
    }
    if (mode === "view" && target && !target.isDir) {
      const seq = viewSeq.current + 1;
      viewSeq.current = seq;
      setView({ text: "", error: null, loading: true });
      void actionsRef.current.readText(target).then((res) => {
        if (seq !== viewSeq.current) return;
        setView({
          text: res.ok ? res.text : "",
          error: res.ok ? null : res.reason,
          loading: false,
        });
      });
      return;
    }
    viewSeq.current += 1;
    setView(null);
  }, [mode]);

  /** 统一执行变更动作：返回错误文案停留在弹窗内，返回 null 关闭弹窗。 */
  const run = async (action: () => Promise<string | null>) => {
    setBusy(true);
    setError(null);
    const message = await action();
    setBusy(false);
    if (message !== null) {
      setError(message);
      return;
    }
    onClose();
  };

  const handleMkdir = (event?: FormEvent) => {
    event?.preventDefault();
    if (busy || nameValue.trim() === "") return;
    void run(() => actionsRef.current.createDir(nameValue));
  };

  const handleRename = (event?: FormEvent) => {
    event?.preventDefault();
    const target = selectedRef.current;
    if (!target || busy || nameValue.trim() === "") return;
    void run(() => actionsRef.current.renameEntry(target, nameValue));
  };

  const handleDelete = () => {
    const targets =
      selectedItemsRef.current.length > 0
        ? selectedItemsRef.current
        : selectedRef.current
          ? [selectedRef.current]
          : [];
    if (targets.length === 0) return;
    void run(() => actionsRef.current.removeEntries(targets));
  };

  const deleteTargets = selectedItems.length > 0 ? selectedItems : selected ? [selected] : [];
  const deleteSummary =
    deleteTargets.length === 1
      ? `确认删除「${deleteTargets[0].name}」${deleteTargets[0].isDir ? "目录" : ""}？删除后无法恢复。`
      : `确认删除选中的 ${deleteTargets.length} 项？删除后无法恢复。`;

  return (
    <>
      <Dialog open={mode === "mkdir"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <form className="space-y-3" onSubmit={handleMkdir}>
            <DialogHeader>
              <DialogTitle>新建目录</DialogTitle>
              <DialogDescription>在 {actions.remoteDir || "当前目录"} 下创建子目录。</DialogDescription>
            </DialogHeader>
            <Input
              value={nameValue}
              placeholder="输入目录名，回车创建"
              autoFocus
              onChange={(event) => setNameValue(event.target.value)}
            />
            {error ? <p className="sftp-error">{error}</p> : null}
            <DialogFooter>
              <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
                取消
              </Button>
              <Button type="submit" disabled={busy || nameValue.trim() === ""}>
                {busy ? "创建中…" : "创建"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "rename"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <form className="space-y-3" onSubmit={handleRename}>
            <DialogHeader>
              <DialogTitle>重命名</DialogTitle>
              <DialogDescription>只改名称，不改变所在目录。</DialogDescription>
            </DialogHeader>
            <Input
              value={nameValue}
              placeholder="输入新名称，回车确认"
              autoFocus
              onChange={(event) => setNameValue(event.target.value)}
            />
            {error ? <p className="sftp-error">{error}</p> : null}
            <DialogFooter>
              <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
                取消
              </Button>
              <Button type="submit" disabled={busy || nameValue.trim() === ""}>
                {busy ? "重命名中…" : "确定"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "delete"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>删除确认</DialogTitle>
            <DialogDescription>{deleteSummary}</DialogDescription>
          </DialogHeader>
          {error ? <p className="sftp-error">{error}</p> : null}
          <DialogFooter>
            <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button variant="danger" type="button" onClick={handleDelete} disabled={busy}>
              {busy ? "删除中…" : "删除"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "view"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent className="max-w-3xl">
          <DialogHeader>
            <DialogTitle>查看文件</DialogTitle>
            <DialogDescription>{selected?.name ?? ""}</DialogDescription>
          </DialogHeader>
          {view?.loading ? (
            <p className="sftp-editor-meta">正在读取远端文件内容…</p>
          ) : (
            <Textarea
              className="sftp-editor"
              value={view?.text ?? ""}
              readOnly
              spellCheck={false}
            />
          )}
          {view?.error ? <p className="sftp-error">{view.error}</p> : null}
          {view && !view.loading && !view.error ? (
            <p className="sftp-editor-meta">
              通过 Agent `cat` 命令只读查看；修改文件或处理大文件请右键下载到本地后编辑再上传。
            </p>
          ) : null}
          <DialogFooter>
            {view && !view.loading && !view.error && view.text ? (
              <Button
                variant="soft"
                type="button"
                onClick={() => void actions.onCopyText(view.text)}
              >
                <Copy className="size-3.5" />
                复制内容
              </Button>
            ) : null}
            <Button variant="ghost" type="button" onClick={onClose}>
              关闭
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
