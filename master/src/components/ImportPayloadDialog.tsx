// 导入载荷弹窗：把在 Linux 构建机编译好的 Phantom ELF 登记到本机 Core。
//
// 视觉沿用 pic/index.html 的对话框卡片与字段样式，与「新建载荷」保持同一套间距。
// 之所以用"路径输入 + 检查文件"而不是系统文件选择器：master 目前没有安装
// tauri-plugin-dialog，新增依赖会扩大运行时权限，路径输入更可控。
import { useState, type FormEvent } from "react";
import { Input } from "./ui/input";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { IconUpload, IconWarning } from "./icons";
import { IMPORT_MAX_BYTES } from "../lib/payloadActions";
import { formatBytes } from "../lib/payloadFormat";
import { localFileStat, localReadBase64, type LocalFileStat } from "../lib/apiClient";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { isListenerRunning, listenerStatus } from "../lib/listenerFormat";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./ui/select";

/** 未指定文件名时的默认导入名；服务端要求以 phantom 开头。 */
const DEFAULT_IMPORT_NAME = "phantom.x64.elf";

/** 在 10.10.10.7 上构建 Phantom 的参考命令。 */
const BUILD_COMMAND = "cargo build --release -p phantom --target x86_64-unknown-linux-musl";

/** 构建产物在该机器上的相对路径。 */
const BUILD_ARTIFACT = "target/x86_64-unknown-linux-musl/release/phantom";

/** 组件入参。 */
export interface ImportPayloadDialogProps {
  /** 可选监听器；导入的产物必须归属其中一个 */
  listeners: ApiListenerSummary[];
  /** 父级导入请求是否进行中；true 时禁用提交与关闭 */
  importing: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交已读取的 base64 产物 */
  onSubmit: (input: { listener: string; name: string; artifactBase64: string }) => void;
}

/** 导入载荷弹窗。父级只在打开时挂载，关闭即销毁并重置表单。 */
export function ImportPayloadDialog({ listeners, importing, onClose, onSubmit }: ImportPayloadDialogProps) {
  // 监听器：默认选第一个运行中的，否则选第一个
  const [listener, setListener] = useState(() => {
    const running = listeners.find(isListenerRunning);
    return running?.name ?? listeners[0]?.name ?? "";
  });
  // 本地 ELF 绝对路径
  const [path, setPath] = useState("");
  // 导入后显示/下载的文件名
  const [name, setName] = useState(DEFAULT_IMPORT_NAME);
  // 「检查文件」得到的元信息；null 表示尚未检查成功
  const [stat, setStat] = useState<LocalFileStat | null>(null);
  // 正在读取本地文件元信息
  const [checking, setChecking] = useState(false);
  // 检查阶段错误（路径、大小、格式）
  const [checkError, setCheckError] = useState<string | null>(null);

  /** 读取并校验本地产物；成功返回元信息，失败在弹窗内展示原因。 */
  const checkFile = async (): Promise<LocalFileStat | null> => {
    const trimmed = path.trim();
    if (trimmed === "") {
      setCheckError("请填写 ELF 产物的完整本地路径");
      return null;
    }
    setChecking(true);
    setCheckError(null);
    try {
      const info = await localFileStat(trimmed);
      if (info.size <= 0) {
        setCheckError("文件为空，请确认构建产物已生成");
        return null;
      }
      if (info.size > IMPORT_MAX_BYTES) {
        setCheckError(`文件 ${formatBytes(info.size)}，超过前端导入上限 ${formatBytes(IMPORT_MAX_BYTES)}`);
        return null;
      }
      setStat(info);
      // 源文件名合法就沿用；否则提示并改用默认名，避免服务端 400
      if (info.name.toLowerCase().startsWith("phantom")) {
        setName(info.name);
      } else {
        setName(DEFAULT_IMPORT_NAME);
        setCheckError(`源文件名「${info.name}」不以 phantom 开头，已改用 ${DEFAULT_IMPORT_NAME}`);
      }
      return info;
    } catch (err) {
      setStat(null);
      setCheckError(`无法读取文件：${err instanceof Error ? err.message : String(err)}`);
      return null;
    } finally {
      setChecking(false);
    }
  };

  /** 提交：必要时先检查文件，再整份读成 base64 交给父级导入。 */
  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (!listener) {
      setCheckError("请先选择一个监听器");
      return;
    }
    // 路径改动后旧的 stat 已失效，必须重新检查
    const current = stat !== null && stat.path === path.trim() ? stat : await checkFile();
    if (current === null) return;

    const finalName = name.trim();
    if (!finalName.toLowerCase().startsWith("phantom")) {
      setCheckError("记录名称必须以 phantom 开头，否则界面无法识别 agent 类型");
      return;
    }

    setCheckError(null);
    try {
      const payload = await localReadBase64(current.path);
      onSubmit({ listener, name: finalName, artifactBase64: payload.content });
    } catch (err) {
      setCheckError(`读取产物内容失败：${err instanceof Error ? err.message : String(err)}`);
    }
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !importing) onClose();
      }}
    >
      <DialogContent className="max-w-[476px]" showCloseButton={!importing} aria-busy={importing}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
              aria-hidden="true"
            >
              <IconUpload className="i-16" />
            </span>
            <div>
              <DialogTitle id="importPayloadTitle">导入载荷</DialogTitle>
              <DialogDescription>
                把 Linux 构建机编译好的 Phantom ELF 登记到本机 Core，不在本机编译。
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <form className="listener-form" onSubmit={(event) => void handleSubmit(event)} noValidate>
          <div className="field">
            <label htmlFor="importPayloadListener">
              监听器<span className="req">必填</span>
            </label>
            <Select
              value={listener || undefined}
              onValueChange={setListener}
              disabled={listeners.length === 0}
            >
              <SelectTrigger id="importPayloadListener" aria-label="选择监听器">
                <SelectValue placeholder={listeners.length === 0 ? "暂无监听器" : "请选择监听器"} />
              </SelectTrigger>
              <SelectContent>
                {listeners.map((item) => (
                  <SelectItem key={item.name} value={item.name}>
                    {item.name} · {item.protocol.toUpperCase()} · {listenerStatus(item).label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {listeners.length === 0 ? (
              <p className="form-hint">请先在「监听管理」创建监听器，再回来导入载荷。</p>
            ) : null}
          </div>

          <div className="field">
            <span className="field-label">产物类型</span>
            <div className="proto-group is-three" role="group" aria-label="导入产物类型">
              <button type="button" className="proto-btn is-active" disabled aria-pressed="true">
                Phantom
              </button>
              <button type="button" className="proto-btn is-active" disabled aria-pressed="true">
                x64
              </button>
              <button type="button" className="proto-btn is-active" disabled aria-pressed="true">
                ELF
              </button>
            </div>
          </div>

          <div className="field">
            <label htmlFor="importPayloadPath">
              本地产物路径<span className="req">必填</span>
            </label>
            <div className="import-path-row">
              <Input
                id="importPayloadPath"
                className={checkError ? "is-invalid" : ""}
                value={path}
                placeholder="D:\build\phantom.x64.elf"
                autoComplete="off"
                aria-invalid={checkError ? "true" : undefined}
                onChange={(event) => {
                  setPath(event.target.value);
                  setStat(null);
                  setCheckError(null);
                }}
              />
              <Button
                variant="soft"
                type="button"
                onClick={() => void checkFile()}
                disabled={checking || importing}
              >
                {checking ? "检查中…" : "检查文件"}
              </Button>
            </div>
            {stat !== null ? (
              <p className="form-hint">
                已确认：{stat.name} · {formatBytes(stat.size)}
              </p>
            ) : null}
            <p className={checkError ? "field-error is-visible" : "field-error"}>{checkError ?? ""}</p>
          </div>

          <div className="field">
            <label htmlFor="importPayloadName">记录名称</label>
            <Input
              id="importPayloadName"
              value={name}
              autoComplete="off"
              onChange={(event) => setName(event.target.value)}
            />
            <p className="form-hint">必须以 phantom 开头；下载时使用该文件名。</p>
          </div>

          <div className="import-plan">
            <p className="import-plan-title">
              <IconWarning className="i-14" /> 在 10.10.10.7 构建
            </p>
            <code>{BUILD_COMMAND}</code>
            <p className="import-plan-path">产物：{BUILD_ARTIFACT}</p>
            <p className="import-plan-warn">
              直接这样编译不会带上回连参数，产物只能存档。请在「载荷管理」点「导出构建脚本」，
              把生成的构建脚本（phantom-build-*.sh）拷到 10.10.10.7 执行（自动注入监听器参数），再把产物
              拷回本机（如 scp）后在此导入。确实要手工编译时，至少注入 PHANTOM_CALLBACK_URL /
              PHANTOM_LISTENER_PUB_KEY / PHANTOM_INIT_SECRET 三个变量。
            </p>
          </div>

          <DialogFooter>
            <Button variant="ghost" type="button" onClick={onClose} disabled={importing}>
              取消
            </Button>
            <Button
              variant="primary"
              type="submit"
              disabled={importing || checking || listeners.length === 0}
            >
              {importing ? "导入中…" : "导入载荷"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
