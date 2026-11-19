// 导出 Phantom 构建脚本弹窗：把当前监听器的回连参数固化成可在 Linux 构建机执行的脚本。
//
// 方案 B：正式环境只运行本机 Core，10.10.10.7 只做编译。脚本包含回连地址、
// ECDH 公钥和初始化密钥，属于敏感材料；界面必须把「chmod 600 + 构建后删除」
// 放在提交按钮之前显式提示，而不是只写在文档里。
import { useState, type FormEvent } from "react";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { IconCode, IconWarning } from "./icons";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { isListenerRunning, listenerStatus, protocolLabel } from "../lib/listenerFormat";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./ui/select";

/** 监听器名过滤用的最大字符数，与后端文件名白名单保持一致。 */
const MAX_FILENAME_CHARS = 48;

/** 生成与服务端一致的脚本文件名：只保留字母、数字、点、下划线和短横线。 */
export function buildScriptFilename(listenerName: string): string {
  const safe = Array.from(listenerName)
    .filter((ch) => /[A-Za-z0-9._-]/.test(ch))
    .slice(0, MAX_FILENAME_CHARS)
    .join("");
  return safe === "" ? "phantom-build.sh" : `phantom-build-${safe}.sh`;
}

/** 组件入参。 */
export interface ExportBuildScriptDialogProps {
  /** 可导出脚本的监听器列表 */
  listeners: ApiListenerSummary[];
  /** 父级导出请求是否进行中；true 时禁用提交与关闭 */
  exporting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 按监听器名生成并保存脚本 */
  onSubmit: (listener: string) => void;
}

/** 导出构建脚本弹窗。父级只在打开时挂载，关闭即销毁并重置选择。 */
export function ExportBuildScriptDialog({
  listeners,
  exporting,
  onClose,
  onSubmit,
}: ExportBuildScriptDialogProps) {
  // 默认选运行中的监听器：构建产物要能立刻回连，停用的监听器没有意义
  const [listener, setListener] = useState(() => {
    const running = listeners.find(isListenerRunning);
    return running?.name ?? listeners[0]?.name ?? "";
  });

  const selected = listeners.find((item) => item.name === listener) ?? null;
  // 下载文件名由监听器名派生，提示里必须用真实文件名，否则操作员会照着提示敲错
  const scriptName = listener === "" ? "phantom-build.sh" : buildScriptFilename(listener);
  // 非 HTTP 监听器没有 Phantom 可用的回调地址，后端会返回 400；提前提示避免白跑一趟
  const nonHttp = selected !== null && selected.protocol.toLowerCase() !== "http";
  // legacy HTTP 监听器不注入 ECDH 公钥，脚本仍能构建但握手缺少会话保护
  const legacy = selected?.config?.config?.legacy_mode === true;

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (listener === "") return;
    onSubmit(listener);
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !exporting) onClose();
      }}
    >
      <DialogContent className="max-w-[476px]" showCloseButton={!exporting} aria-busy={exporting}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
              aria-hidden="true"
            >
              <IconCode className="i-16" />
            </span>
            <div>
              <DialogTitle id="exportBuildScriptTitle">导出构建脚本</DialogTitle>
              <DialogDescription>
                生成在 Linux 构建机执行的脚本，把监听器的回连参数固化进 Phantom。
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <div className="field">
            <label htmlFor="exportBuildScriptListener">
              监听器<span className="req">必填</span>
            </label>
            <Select
              value={listener || undefined}
              onValueChange={setListener}
              disabled={listeners.length === 0 || exporting}
            >
              <SelectTrigger id="exportBuildScriptListener" aria-label="选择监听器">
                <SelectValue placeholder={listeners.length === 0 ? "暂无监听器" : "请选择监听器"} />
              </SelectTrigger>
              <SelectContent>
                {listeners.map((item) => (
                  <SelectItem key={item.name} value={item.name}>
                    {item.name} · {protocolLabel(item.protocol)} · {listenerStatus(item).label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {listeners.length === 0 ? (
              <p className="form-hint">请先在「监听管理」创建监听器，再回来导出构建脚本。</p>
            ) : null}
          </div>

          {nonHttp ? (
            <p className="field-error is-visible">
              <IconWarning className="i-14" /> Phantom 只支持 HTTP 监听器，请换一个再导出。
            </p>
          ) : null}
          {legacy ? (
            <p className="form-hint">
              该监听器是 legacy 模式：脚本不会注入 ECDH 公钥，产物可回连但握手没有会话保护。
            </p>
          ) : null}

          <div className="import-plan">
            <p className="import-plan-title">
              <IconWarning className="i-14" /> 在 10.10.10.7 执行
            </p>
            <code>chmod 600 {scriptName}</code>
            <code>bash {scriptName} &lt;仓库根目录&gt;</code>
            <p className="import-plan-path">产物：target/x86_64-unknown-linux-musl/release/phantom</p>
            <p className="import-plan-warn">
              脚本包含 PHANTOM_INIT_SECRET 等敏感参数。只通过可信通道拷贝，构建完成后执行 rm -f {scriptName}{" "}
              删除；产物拷回本机后用「导入载荷」登记。
            </p>
          </div>

          <DialogFooter>
            <Button variant="ghost" type="button" onClick={onClose} disabled={exporting}>
              取消
            </Button>
            <Button
              variant="primary"
              type="submit"
              disabled={exporting || listeners.length === 0 || listener === "" || nonHttp}
            >
              {exporting ? "导出中…" : "导出脚本"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
