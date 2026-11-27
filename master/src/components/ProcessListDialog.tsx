// 进程列表弹窗：会话抽屉里「查看进程」的旧入口保留，内容复用工作台同一块进程面板。
//
// 弹窗只负责外壳（标题 / 尺寸 / 关闭），取数与三态展示全在 ProcessPanel，
// 避免内嵌标签和弹窗各写一套 ps 解析。
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { IconList } from "./icons";
import { ProcessPanel } from "../pages/process/ProcessPanel";

/** 进程列表弹窗入参。 */
export interface ProcessListDialogProps {
  /** 目标 agent 的 8 位短 id */
  agentId: string;
  /** 主机名，用于标题副文案 */
  host: string;
  /** 关闭弹窗 */
  onClose: () => void;
}

/** 进程列表弹窗。 */
export function ProcessListDialog({ agentId, host, onClose }: ProcessListDialogProps) {
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent className="max-w-[720px]">
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
              aria-hidden="true"
            >
              <IconList className="i-16" />
            </span>
            <div>
              <DialogTitle>进程列表</DialogTitle>
              <DialogDescription>
                <span className="mono">{agentId}</span> · {host} · 实时读取 agent 进程表
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <ProcessPanel agentId={agentId} host={host} />

        <DialogFooter>
          <Button variant="soft" type="button" onClick={onClose}>
            关闭
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
