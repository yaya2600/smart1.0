// SFTP 受控弹窗组：新建目录 / 新建文件 / 重命名 / 删除确认（支持批量与非空目录） / 在线编辑。
// 弹窗状态全在本组件，父组件只传当前模式；表单均支持回车提交，迟到读取用序号作废。
import { useEffect, useRef, useState, type FormEvent } from "react";
import { Button } from "../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Input } from "../../../components/ui/input";
import { Textarea } from "../../../components/ui/textarea";
import type { SftpEntry } from "../../../lib/sftpApi";
import type { SftpController } from "./useSftp";

/** 当前打开的弹窗；null 表示全部关闭。 */
export type SftpDialogMode = "mkdir" | "mkfile" | "rename" | "delete" | "edit" | null;

/** 在线编辑状态：loading=读取中，reason 非空=不可编辑并展示原因。 */
interface EditState {
  text: string;
  reason: string | null;
  loading: boolean;
}

/** SFTP 弹窗组。 */
export function SftpDialogs({
  controller,
  selected,
  selectedItems,
  mode,
  onClose,
}: {
  controller: SftpController;
  selected: SftpEntry | null;
  selectedItems: readonly SftpEntry[];
  mode: SftpDialogMode;
  onClose: () => void;
}) {
  const [busy, setBusy] = useState(false);
  /** 新建目录 / 新建文件 / 重命名共用一份输入值：弹窗互斥。 */
  const [nameValue, setNameValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [edit, setEdit] = useState<EditState | null>(null);
  /** 编辑读取序号：关窗后迟到的读取结果不能把弹窗内容写回来。 */
  const editSeq = useRef(0);
  const controllerRef = useRef(controller);
  controllerRef.current = controller;
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const selectedItemsRef = useRef(selectedItems);
  selectedItemsRef.current = selectedItems;

  useEffect(() => {
    setBusy(false);
    setError(null);
    const target = selectedRef.current;
    if (mode === "mkdir" || mode === "mkfile") {
      setNameValue("");
      setEdit(null);
      return;
    }
    if (mode === "rename") {
      setNameValue(target?.name ?? "");
      setEdit(null);
      return;
    }
    if (mode === "delete") {
      setEdit(null);
      return;
    }
    if (mode === "edit" && target && !target.isDir) {
      const seq = editSeq.current + 1;
      editSeq.current = seq;
      setEdit({ text: "", reason: null, loading: true });
      void controllerRef.current.readText(target).then((result) => {
        if (seq !== editSeq.current) return;
        setEdit({
          text: result.ok ? result.text : "",
          reason: result.ok ? null : result.reason,
          loading: false,
        });
      });
      return;
    }
    editSeq.current += 1;
    setEdit(null);
  }, [mode]);

  /** 统一跑一次动作：返回错误文案就停在弹窗里，返回 null 就关闭。 */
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
    void run(() => controllerRef.current.createDir(nameValue));
  };

  const handleMkfile = (event?: FormEvent) => {
    event?.preventDefault();
    if (busy || nameValue.trim() === "") return;
    void run(() => controllerRef.current.createFile(nameValue));
  };

  const handleRename = (event?: FormEvent) => {
    event?.preventDefault();
    const target = selectedRef.current;
    if (!target || busy || nameValue.trim() === "") return;
    void run(() => controllerRef.current.renameEntry(target, nameValue));
  };

  const handleDelete = () => {
    const targets =
      selectedItemsRef.current.length > 0
        ? selectedItemsRef.current
        : selectedRef.current
          ? [selectedRef.current]
          : [];
    if (targets.length === 0) return;
    void run(() => controllerRef.current.removeEntries(targets));
  };

  const handleSave = () => {
    const target = selectedRef.current;
    const current = edit;
    if (!target || !current || current.reason !== null) return;
    void run(() => controllerRef.current.writeText(target.path, current.text));
  };

  const deleteTargets = selectedItems.length > 0 ? selectedItems : selected ? [selected] : [];
  const deleteSummary =
    deleteTargets.length === 1
      ? `确认删除「${deleteTargets[0].name}」${deleteTargets[0].isDir ? "及其下全部内容" : ""}？删除后无法恢复。`
      : `确认删除选中的 ${deleteTargets.length} 项（含非空目录将一并清空）？删除后无法恢复。`;

  return (
    <>
      <Dialog open={mode === "mkdir"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <form className="space-y-3" onSubmit={handleMkdir}>
            <DialogHeader>
              <DialogTitle>新建目录</DialogTitle>
              <DialogDescription>在 {controller.path} 下创建子目录。</DialogDescription>
            </DialogHeader>
            <Input
              value={nameValue}
              placeholder="输入目录名，回车创建"
              autoFocus
              onChange={(event) => setNameValue(event.target.value)}
            />
            {error && <p className="sftp-error">{error}</p>}
            <DialogFooter>
              <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
                取消
              </Button>
              <Button type="submit" disabled={busy || nameValue.trim() === ""}>
                创建
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "mkfile"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <form className="space-y-3" onSubmit={handleMkfile}>
            <DialogHeader>
              <DialogTitle>新建文件</DialogTitle>
              <DialogDescription>在 {controller.path} 下创建空文件。</DialogDescription>
            </DialogHeader>
            <Input
              value={nameValue}
              placeholder="输入文件名（如 notes.txt），回车创建"
              autoFocus
              onChange={(event) => setNameValue(event.target.value)}
            />
            {error && <p className="sftp-error">{error}</p>}
            <DialogFooter>
              <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
                取消
              </Button>
              <Button type="submit" disabled={busy || nameValue.trim() === ""}>
                创建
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
            {error && <p className="sftp-error">{error}</p>}
            <DialogFooter>
              <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
                取消
              </Button>
              <Button type="submit" disabled={busy || nameValue.trim() === ""}>
                确定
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
          {error && <p className="sftp-error">{error}</p>}
          <DialogFooter>
            <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button variant="danger" type="button" onClick={handleDelete} disabled={busy}>
              删除
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "edit"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent className="max-w-3xl">
          <DialogHeader>
            <DialogTitle>编辑文件</DialogTitle>
            <DialogDescription>{selected?.path ?? ""}</DialogDescription>
          </DialogHeader>
          {edit?.loading ? (
            <p className="sftp-editor-meta">正在读取远端内容…</p>
          ) : (
            <Textarea
              className="sftp-editor"
              value={edit?.text ?? ""}
              spellCheck={false}
              disabled={edit?.reason !== null}
              onChange={(event) =>
                setEdit((current) => (current ? { ...current, text: event.target.value } : current))
              }
            />
          )}
          {edit?.reason && <p className="sftp-error">{edit.reason}</p>}
          {error && <p className="sftp-error">{error}</p>}
          {edit && !edit.loading && edit.reason === null && (
            <p className="sftp-editor-meta">
              保存会覆盖远端文件；超过 4 MiB 的文件请右键下载到本地编辑。
            </p>
          )}
          <DialogFooter>
            <Button variant="ghost" type="button" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button
              type="button"
              onClick={handleSave}
              disabled={busy || !edit || edit.loading || edit.reason !== null}
            >
              保存
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
