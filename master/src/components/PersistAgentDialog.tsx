// Agent 持久化 / 开机自启管理弹窗：基于 shadcn Dialog，按 Specter（7 种）与 Phantom（3 种）
// 列出真实支持的持久化方式，支持一键安装与移除，成功后由后端 3000 回包自动回写状态。
import { useState } from "react";
import { ShieldCheck } from "lucide-react";
import type { SessionRecord } from "../lib/sessionTypes";
import {
  PHANTOM_BOOT_COMMAND,
  manageAgentPersistence,
  persistenceOptionsFor,
} from "../lib/persistenceAgent";
import { formatPersistenceList } from "../lib/sessionInstallFormat";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { Input } from "./ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./ui/select";

/** 持久化弹窗入参。 */
export interface PersistAgentDialogProps {
  /** 目标会话记录 */
  row: SessionRecord;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 操作完成提示回调 */
  onResult: (message: string, tone: "success" | "warn" | "error") => void;
}

/** 根据会话当前路径推导默认启动命令。 */
function defaultInstallCommand(row: SessionRecord): string {
  if (row.agent === "Phantom") {
    return row.processPath.trim() ? `${row.processPath.trim()} >/var/log/phantom.log 2>&1` : PHANTOM_BOOT_COMMAND;
  }
  return row.processPath.trim();
}

/** Agent 持久化 / 自启管理弹窗。 */
export function PersistAgentDialog({ row, onClose, onResult }: PersistAgentDialogProps) {
  const options = persistenceOptionsFor(row.agent);
  const [methodId, setMethodId] = useState<string>(() => String(options[0]?.methodId ?? 1));
  const [command, setCommand] = useState<string>(() => defaultInstallCommand(row));
  const [busy, setBusy] = useState<"install" | "remove" | null>(null);

  const selected = options.find((item) => String(item.methodId) === methodId) ?? options[0];
  const installed = row.persistence ?? [];

  const submit = async (install: boolean) => {
    if (!selected || busy !== null) return;
    if (install && !command.trim()) {
      onResult("请填写启动命令或可执行文件路径", "warn");
      return;
    }
    setBusy(install ? "install" : "remove");
    try {
      await manageAgentPersistence(row.id, selected.methodId, install, command.trim());
      onResult(
        install
          ? `已向 ${row.host} 下发「${selected.label}」安装指令，回包成功后自动更新状态`
          : `已向 ${row.host} 下发「${selected.label}」移除指令`,
        "success",
      );
      onClose();
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      onResult(`持久化操作失败：${msg}`, "error");
    } finally {
      setBusy(null);
    }
  };

  return (
    <Dialog open onOpenChange={(open) => !open && busy === null && onClose()}>
      <DialogContent className="max-w-[460px]" showCloseButton={busy === null} aria-busy={busy !== null}>
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <ShieldCheck className="size-4 text-primary" />
            自启 / 持久化管理
          </DialogTitle>
          <DialogDescription>
            {row.host}（{row.agent} · <span className="font-mono">{row.id}</span>）
          </DialogDescription>
        </DialogHeader>

        <div className="grid gap-3 py-1">
          <div className="flex items-center justify-between rounded-sm border border-line bg-surface-2 px-3 py-2 text-xs">
            <span className="text-text-3">当前已记录状态</span>
            <Badge tone={installed.length > 0 ? "success" : "muted"}>
              {formatPersistenceList(installed)}
            </Badge>
          </div>

          <label className="grid gap-1.5">
            <span className="text-xs font-medium text-text-2">持久化方式</span>
            <Select value={methodId} onValueChange={setMethodId} disabled={busy !== null}>
              <SelectTrigger className="h-8 text-xs">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {options.map((item) => (
                  <SelectItem key={item.methodId} value={String(item.methodId)}>
                    {item.label}
                    {item.requiresAdmin ? "（需管理员）" : ""}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {selected ? <span className="text-[11px] text-text-3">{selected.description}</span> : null}
          </label>

          <label className="grid gap-1.5">
            <span className="text-xs font-medium text-text-2">目标启动命令 / 可执行路径</span>
            <Input
              value={command}
              onChange={(event) => setCommand(event.target.value)}
              placeholder={row.agent === "Phantom" ? PHANTOM_BOOT_COMMAND : "C:\\ProgramData\\SmartLink\\specter.exe"}
              className="h-8 font-mono text-xs"
              disabled={busy !== null}
            />
            <span className="text-[11px] text-text-3">
              安装时写入该路径；移除时按方式清理，无需填写路径。
            </span>
          </label>
        </div>

        <DialogFooter>
          <Button type="button" variant="ghost" size="sm" disabled={busy !== null} onClick={onClose}>
            取消
          </Button>
          <Button
            type="button"
            variant="danger-soft"
            size="sm"
            disabled={busy !== null || !selected}
            onClick={() => void submit(false)}
          >
            {busy === "remove" ? "移除中…" : "移除该项"}
          </Button>
          <Button
            type="button"
            variant="primary"
            size="sm"
            disabled={busy !== null || !selected}
            onClick={() => void submit(true)}
          >
            {busy === "install" ? "安装中…" : "安装自启"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
