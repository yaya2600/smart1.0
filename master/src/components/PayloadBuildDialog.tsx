// 新建载荷弹窗：把构建参数翻译成 `POST /api/v1/payloads/build` 的请求体。
//
// 视觉沿用 pic/index.html 的对话框（476px 卡片、分段按钮、底部操作条），
// 与「新建监听器」保持同一套字段样式。
import { useEffect, useState, type FormEvent } from "react";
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
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./ui/select";
import { IconDownload } from "./icons";
import { AGENT_LABELS, AGENT_ORDER } from "../lib/payloadFormat";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { isListenerRunning, listenerStatus } from "../lib/listenerFormat";
import type { PayloadAgent, PayloadArch, PayloadBuildInput, PayloadFormat } from "../lib/payloadTypes";

/** 架构档位；顺序即按钮顺序。 */
const ARCH_OPTIONS: PayloadArch[] = ["x64", "x86"];

/**
 * 输出格式档位；顺序即按钮顺序。
 *
 * 后两档只对 Demon / Archon 开放：`staged` 是 stager，`raw` 是裸 shellcode。
 */
const FORMAT_OPTIONS: PayloadFormat[] = ["exe", "dll", "bin", "staged", "raw"];

/** AMSI/ETW 下拉项；空值表示沿用 profile 默认。 */
const AMSI_OPTIONS: { value: "" | "hwbp" | "patch" | "none"; label: string }[] = [
  { value: "", label: "跟随 profile 默认" },
  { value: "hwbp", label: "硬件断点（hwbp）" },
  { value: "patch", label: "内存补丁（patch）" },
  { value: "none", label: "关闭绕过（none）" },
];

/** Radix Select 不允许用空字符串做选项值，这里用哨兵映射“跟随 profile”。 */
const AMSI_FOLLOW_PROFILE = "__follow_profile__";

/** 休眠秒数下限；0 会让 agent 不进入休眠，容易暴露。 */
const SLEEP_MIN = 1;

/** 休眠秒数上限：一天。超过一天的休眠在真实行动中没有意义。 */
const SLEEP_MAX = 86_400;

/** 只有固定产物为 exe 的 Rust agent；切换时强制架构与格式。 */
const RUST_AGENTS: PayloadAgent[] = ["phantom", "specter"];

/** 组件入参。 */
export interface PayloadBuildDialogProps {
  /** 可选的监听器列表；为空时禁用提交 */
  listeners: ApiListenerSummary[];
  /** 父级提交请求是否进行中；true 时禁用提交与关闭 */
  submitting: boolean;
  /** 本机 Core 所在主机能否构建 Phantom；false 时禁用 Phantom 选项 */
  phantomBuildable: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交合法表单 */
  onSubmit: (input: PayloadBuildInput) => void;
}

/** 新建载荷弹窗。父级只在打开时挂载，关闭即销毁并重置表单。 */
export function PayloadBuildDialog({
  listeners,
  submitting,
  phantomBuildable,
  onClose,
  onSubmit,
}: PayloadBuildDialogProps) {
  // 监听器：默认选第一个运行中的，否则选第一个；没有监听器时留空
  const [listener, setListener] = useState(() => {
    const running = listeners.find(isListenerRunning);
    return running?.name ?? listeners[0]?.name ?? "";
  });
  // agent 类型
  const [agent, setAgent] = useState<PayloadAgent>("demon");
  // 目标架构
  const [arch, setArch] = useState<PayloadArch>("x64");
  // 输出格式
  const [format, setFormat] = useState<PayloadFormat>("exe");
  // 休眠秒数（字符串，空表示跟随 profile）
  const [sleep, setSleep] = useState("");
  // AMSI/ETW 模式
  const [amsi, setAmsi] = useState<"" | "hwbp" | "patch" | "none">("");
  // 监听器字段错误
  const [listenerError, setListenerError] = useState<string | null>(null);
  // 休眠字段错误
  const [sleepError, setSleepError] = useState<string | null>(null);

  // Rust agent 的构建管线只产出 exe，且目标是 64 位；切换时同步纠正另外两个字段
  const isRustAgent = RUST_AGENTS.includes(agent);

  // 能力查询晚于弹窗打开时，可能先选中 Phantom；确认不可构建后回退到 Demon，
  // 避免提交按钮仍可点击、最终由服务端报错。
  useEffect(() => {
    if (agent === "phantom" && !phantomBuildable) setAgent("demon");
  }, [agent, phantomBuildable]);

  useEffect(() => {
    if (!isRustAgent) return;
    setArch("x64");
    setFormat("exe");
  }, [isRustAgent]);

  // x86 没有 DllLdr 前置块，core 会直接拒绝 raw；切换架构时自动退回 exe，
  // 避免用户提交一个必然失败的任务（core 仍是最终判定的权威）。
  useEffect(() => {
    if (arch === "x86" && format === "raw") setFormat("exe");
  }, [arch, format]);

  /** 提交前校验：监听器必选，休眠秒数必须是范围内的整数。 */
  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    let valid = true;

    if (!listener) {
      setListenerError("请先选择一个监听器");
      valid = false;
    }

    let sleepValue: number | undefined;
    const sleepText = sleep.trim();
    if (sleepText !== "") {
      if (!/^\d+$/.test(sleepText)) {
        setSleepError("休眠秒数必须是整数");
        valid = false;
      } else {
        sleepValue = Number(sleepText);
        if (sleepValue < SLEEP_MIN || sleepValue > SLEEP_MAX) {
          setSleepError(`休眠秒数需在 ${SLEEP_MIN}–${SLEEP_MAX} 之间`);
          valid = false;
        }
      }
    }

    if (!valid) return;

    onSubmit({
      listener,
      agent,
      arch,
      format,
      sleep: sleepValue,
      amsi_etw: amsi === "" ? undefined : amsi,
    });
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !submitting) onClose();
      }}
    >
      <DialogContent className="max-w-[476px]" showCloseButton={!submitting} aria-busy={submitting}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
              aria-hidden="true"
            >
              <IconDownload className="i-16" />
            </span>
            <div>
              <DialogTitle id="payloadDialogTitle">新建载荷</DialogTitle>
              <DialogDescription>构建在本机 Core 后台执行，完成后可在列表中下载。</DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <div className="field">
            <label htmlFor="payloadListener">
              监听器<span className="req">必填</span>
            </label>
            <Select
              value={listener || undefined}
              disabled={listeners.length === 0}
              onValueChange={(value) => {
                setListener(value);
                setListenerError(null);
              }}
            >
              <SelectTrigger
                id="payloadListener"
                aria-label="选择监听器"
                aria-invalid={listenerError ? "true" : undefined}
                className={listenerError ? "border-danger" : undefined}
              >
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
              <p className="form-hint">请先在「监听管理」创建监听器，再回来构建载荷。</p>
            ) : null}
            <p className={listenerError ? "field-error is-visible" : "field-error"}>{listenerError ?? ""}</p>
          </div>

          <div className="field">
            <span className="field-label">Agent</span>
            <div className="proto-group" role="group" aria-label="Agent 类型">
              {AGENT_ORDER.map((value) => {
                const active = value === agent;
                // Phantom 依赖 Linux 工具链；在 Windows 主机上提前禁用
                const disabled = value === "phantom" && !phantomBuildable;
                return (
                  <button
                    key={value}
                    type="button"
                    className={active ? "proto-btn is-active" : "proto-btn"}
                    aria-pressed={active}
                    disabled={disabled}
                    title={
                      disabled ? "Phantom 需要在 Linux 主机上构建，或在 Windows/macOS 上安装 zig 交叉编译" : undefined
                    }
                    onClick={() => setAgent(value)}
                  >
                    {AGENT_LABELS[value]}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="field-row payload-choice-row">
            <div className="field">
              <span className="field-label">目标架构</span>
              <div className="proto-group is-two" role="group" aria-label="目标架构">
                {ARCH_OPTIONS.map((value) => {
                  const active = value === arch;
                  const disabled = isRustAgent && value !== "x64";
                  return (
                    <button
                      key={value}
                      type="button"
                      className={active ? "proto-btn is-active" : "proto-btn"}
                      aria-pressed={active}
                      disabled={disabled}
                      onClick={() => setArch(value)}
                    >
                      {value}
                    </button>
                  );
                })}
              </div>
            </div>
            <div className="field">
              <span className="field-label">输出格式</span>
              <div className="proto-group is-five" role="group" aria-label="输出格式">
                {FORMAT_OPTIONS.map((value) => {
                  const active = value === format;
                  // Rust agent 只产出 exe；非 Rust agent 在 x86 下不能选裸 shellcode
                  const disabled = isRustAgent && value !== "exe" ? true : value === "raw" && arch === "x86";
                  // 禁用原因写进 title，鼠标悬停能看到为什么点不动
                  const title =
                    isRustAgent && value !== "exe"
                      ? "Rust agent 只产出 64 位 exe"
                      : value === "raw" && arch === "x86"
                        ? "Raw Shellcode 仅支持 x64"
                        : value === "staged"
                          ? "分阶段载荷：先落地 stager，再从监听器拉取后续 shellcode"
                          : value === "raw"
                            ? "裸 shellcode：需外部加载器注入，仅 x64"
                            : undefined;
                  return (
                    <button
                      key={value}
                      type="button"
                      className={active ? "proto-btn is-active" : "proto-btn"}
                      aria-pressed={active}
                      disabled={disabled}
                      title={title}
                      onClick={() => setFormat(value)}
                    >
                      {value.toUpperCase()}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>

          <div className="field-row is-even">
            <div className="field">
              <label htmlFor="payloadSleep">休眠秒数</label>
              <Input
                id="payloadSleep"
                className={sleepError ? "is-invalid" : ""}
                value={sleep}
                placeholder="跟随 profile"
                inputMode="numeric"
                autoComplete="off"
                aria-invalid={sleepError ? "true" : undefined}
                onChange={(event) => {
                  setSleep(event.target.value);
                  setSleepError(null);
                }}
              />
              <p className={sleepError ? "field-error is-visible" : "field-error"}>{sleepError ?? ""}</p>
            </div>
            <div className="field">
              <label htmlFor="payloadAmsi">AMSI / ETW</label>
              <Select
                value={amsi || AMSI_FOLLOW_PROFILE}
                onValueChange={(value) =>
                  setAmsi(value === AMSI_FOLLOW_PROFILE ? "" : (value as typeof amsi))
                }
              >
                <SelectTrigger id="payloadAmsi" aria-label="选择 AMSI / ETW 绕过方式">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {AMSI_OPTIONS.map((option) => (
                    <SelectItem key={option.value || "default"} value={option.value || AMSI_FOLLOW_PROFILE}>
                      {option.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              {agent === "specter" ? (
                <p className="form-hint">
                  Specter 的硬件断点是线程级的：每次 execute-assembly 在当前工作线程安装 Dr0 /
                  Dr1，执行结束即恢复；安装失败只记录警告，程序集继续执行。
                </p>
              ) : null}
            </div>
          </div>

          <p className="form-note">
            {phantomBuildable
              ? isRustAgent
                ? "Phantom / Specter 是 Rust agent，只产出 64 位二进制（Specter 为 Windows 可执行文件，Phantom 为 Linux ELF），架构与格式已锁定。"
                : "Demon / Archon 由 C/ASM 交叉编译，支持 x64 / x86 与 exe / dll / bin / staged / raw；raw 仅 x64。"
              : "未找到 zig，无法在本机交叉编译 Phantom。请安装 zig 并加入 PATH（或设置 ZIG 指向 zig 可执行文件），或改在 Linux 构建机上生成后导入。"}
          </p>

          <DialogFooter>
            <Button variant="ghost" type="button" onClick={onClose} disabled={submitting}>
              取消
            </Button>
            <Button variant="primary" type="submit" disabled={submitting || listeners.length === 0}>
              {submitting ? "提交中…" : "开始构建"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
