// 统一列表的远程目标弹窗：新建 / 编辑表单与删除二次确认。
// 只做渲染，保存与删除的业务动作由页面统一处理，避免列表与弹窗各写一套。
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Button } from "../../../components/ui/button";
import type { RemoteProtocol, RemoteTarget } from "../../../lib/remoteApi";
import { TargetForm, type TargetFormSubmit } from "../../remote/TargetForm";
import { targetDisplayTitle } from "../../remote/TargetList";

/** 表单状态：新建带默认协议，编辑带原目标，关闭为 null。 */
export type RemoteFormState =
  | { mode: "create"; protocol: RemoteProtocol }
  | { mode: "edit"; target: RemoteTarget }
  | null;

export interface OverviewRemoteDialogsProps {
  /** 当前表单状态 */
  form: RemoteFormState;
  /** 待删除目标；null 表示不显示确认框 */
  deleteTarget: RemoteTarget | null;
  /** 删除请求进行中 */
  deleting: boolean;
  /** 新建时的默认协议 */
  defaultProtocol: RemoteProtocol;
  /** 关闭表单 */
  onCloseForm: () => void;
  /** 保存表单 */
  onSubmit: (submit: TargetFormSubmit) => Promise<void>;
  /** 取消删除 */
  onCancelDelete: () => void;
  /** 确认删除 */
  onConfirmDelete: () => void;
}

/** 渲染两个远程目标弹窗；都只在打开时挂载。 */
export function OverviewRemoteDialogs({
  form,
  deleteTarget,
  deleting,
  defaultProtocol,
  onCloseForm,
  onSubmit,
  onCancelDelete,
  onConfirmDelete,
}: OverviewRemoteDialogsProps) {
  return (
    <>
      {/* key 保证新建与编辑切换时表单状态不会串 */}
      {form !== null ? (
        <TargetForm
          key={form.mode === "edit" ? `edit-${form.target.id}` : "create"}
          target={form.mode === "edit" ? form.target : null}
          defaultProtocol={form.mode === "create" ? form.protocol : defaultProtocol}
          onClose={onCloseForm}
          onSubmit={onSubmit}
        />
      ) : null}

      {deleteTarget !== null ? (
        <Dialog
          open
          onOpenChange={(next) => {
            if (!next && !deleting) onCancelDelete();
          }}
        >
          <DialogContent className="remote-delete-dialog" showCloseButton={!deleting} aria-busy={deleting}>
            <DialogHeader>
              <DialogTitle>删除远程目标</DialogTitle>
              <DialogDescription>删除后需要重新录入地址与凭据。</DialogDescription>
            </DialogHeader>
            <div className="remote-delete-target">
              <span className="remote-delete-name">{targetDisplayTitle(deleteTarget)}</span>
              <span className="mono">
                {deleteTarget.host}:{deleteTarget.port}
              </span>
            </div>
            <DialogFooter>
              <Button type="button" variant="ghost" disabled={deleting} onClick={onCancelDelete}>
                取消
              </Button>
              <Button type="button" variant="danger" disabled={deleting} onClick={onConfirmDelete}>
                {deleting ? "删除中…" : "确认删除"}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
    </>
  );
}