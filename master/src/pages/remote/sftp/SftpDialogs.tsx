// SFTP 四个受控弹窗：新建目录 / 重命名 / 删除确认 / 在线编辑。
// 弹窗状态全在本组件，父组件只传当前模式；模式一变就重置，迟到读取用序号作废。
import { useEffect, useRef, useState } from "react";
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
export type SftpDialogMode = "mkdir" | "rename" | "delete" | "edit" | null;

/** 在线编辑状态：loading=读取中，reason 非空=不可编辑并展示原因。 */
interface EditState {
  text: string;
  reason: string | null;
  loading: boolean;
}

/**
 * SFTP 弹窗组。
 * @param controller useSftp 状态机；动作成功后由 controller 内部弹 Toast 并刷新目录
 * @param selected 当前选中项；重命名 / 删除 / 编辑需要它
 * @param mode 当前弹窗模式；null 时全部关闭
 * @param onClose 关闭弹窗（父组件把 mode 置 null）
 */
export function SftpDialogs({
  controller,
  selected,
  mode,
  onClose,
}: {
  controller: SftpController;
  selected: SftpEntry | null;
  mode: SftpDialogMode;
  onClose: () => void;
}) {
  const [busy, setBusy] = useState(false);
  /** 新建 / 重命名共用一份输入值：两个弹窗不会同时开。 */
  const [nameValue, setNameValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [edit, setEdit] = useState<EditState | null>(null);
  /** 编辑读取序号：关窗后迟到的读取结果不能把弹窗内容写回来。 */
  const editSeq = useRef(0);
  // 回调与选中项放 ref：effect 只跟 mode 走，避免每次渲染都重放一次远端读取。
  const controllerRef = useRef(controller);
  controllerRef.current = controller;
  const selectedRef = useRef(selected);
  selectedRef.current = selected;

  useEffect(() => {
    setBusy(false);
    setError(null);
    const target = selectedRef.current;
    if (mode === "mkdir") {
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
    // mode=null 或没有可编辑目标：作废在途读取并清空编辑态。
    editSeq.current += 1;
    setEdit(null);
  }, [mode]);

  /** 统一跑一次动作：返回错误文案就停在弹窗里，返回 null 就关闭。 */
  const run = async (action: () => Promise<string | null>) => {
    setBusy(true);
    const message = await action();
    setBusy(false);
    if (message !== null) {
      setError(message);
      return;
    }
    onClose();
  };

  const handleMkdir = () => void run(() => controllerRef.current.createDir(nameValue));

  const handleRename = () => {
    const target = selectedRef.current;
    if (!target) return;
    void run(() => controllerRef.current.renameEntry(target, nameValue));
  };

  const handleDelete = () => {
    const target = selectedRef.current;
    if (!target) return;
    void run(() => controllerRef.current.removeEntry(target));
  };

  const handleSave = () => {
    const target = selectedRef.current;
    const current = edit;
    if (!target || !current || current.reason !== null) return;
    void run(() => controllerRef.current.writeText(target.path, current.text));
  };

  return (
    <>
      <Dialog open={mode === "mkdir"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>新建目录</DialogTitle>
            <DialogDescription>在当前目录 {controller.path} 下创建子目录。</DialogDescription>
          </DialogHeader>
          <Input
            value={nameValue}
            placeholder="目录名"
            autoFocus
            onChange={(event) => setNameValue(event.target.value)}
          />
          {error && <p className="sftp-error">{error}</p>}
          <DialogFooter>
            <Button variant="ghost" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button onClick={handleMkdir} disabled={busy || nameValue.trim() === ""}>
              创建
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "rename"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>重命名</DialogTitle>
            <DialogDescription>只改名称，不改变所在目录。</DialogDescription>
          </DialogHeader>
          <Input
            value={nameValue}
            placeholder="新名称"
            autoFocus
            onChange={(event) => setNameValue(event.target.value)}
          />
          {error && <p className="sftp-error">{error}</p>}
          <DialogFooter>
            <Button variant="ghost" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button onClick={handleRename} disabled={busy || nameValue.trim() === ""}>
              确定
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={mode === "delete"} onOpenChange={(open) => (open ? undefined : onClose())}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>删除确认</DialogTitle>
            <DialogDescription>
              确认删除「{selected?.name ?? ""}」？删除后无法恢复。
            </DialogDescription>
          </DialogHeader>
          {error && <p className="sftp-error">{error}</p>}
          <DialogFooter>
            <Button variant="ghost" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button variant="danger" onClick={handleDelete} disabled={busy}>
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
          {edit && !edit.loading && edit.reason === null && (
            <p className="sftp-editor-meta">保存会覆盖远端文件；超过 4 MiB 的文本本轮不支持在线编辑。</p>
          )}
          <DialogFooter>
            <Button variant="ghost" onClick={onClose} disabled={busy}>
              取消
            </Button>
            <Button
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