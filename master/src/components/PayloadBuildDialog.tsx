// 新建载荷弹窗：把构建参数翻译成 `POST /api/v1/payloads/build` 的请求体。
//
// 视觉沿用 pic/index.html 的对话框（476px 卡片、分段按钮、底部操作条），
// 与「新建监听器」保持同一套字段样式。
import { useEffect, useState, type FormEvent } from "react";
import { IconClose, IconDownload } from "./icons";
import { AGENT_LABELS, AGENT_ORDER } from "../lib/payloadFormat";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { isListenerRunning, listenerStatus } from "../lib/listenerFormat";
import type {
  PayloadAgent,
  PayloadArch,
  PayloadBuildInput,
  PayloadFormat,
} from "../lib/payloadTypes";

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
  /** 当前 teamserver 主机能否构建 Phantom；false 时禁用 Phantom 选项 */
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

  // Esc 关闭；提交中不响应，避免请求悬空
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, submitting]);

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
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !submitting) onClose();
      }}
    >
      <div className="dialog" role="dialog" aria-modal="true" aria-labelledby="payloadDialogTitle">
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconDownload className="i-16" />
            </span>
            <div>
              <h2 id="payloadDialogTitle">新建载荷</h2>
              <p>构建在 teamserver 后台执行，完成后可在列表中下载。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭新建载荷"
            onClick={onClose}
            disabled={submitting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <div className="field">
            <label htmlFor="payloadListener">
              监听器<span className="req">必填</span>
            </label>
            <select
              id="payloadListener"
              className={listenerError ? "is-invalid" : ""}
              value={listener}
              disabled={listeners.length === 0}
              aria-invalid={listenerError ? "true" : undefined}
              onChange={(event) => {
                setListener(event.target.value);
                setListenerError(null);
              }}
            >
              {listeners.length === 0 ? <option value="">暂无监听器</option> : null}
              {listeners.map((item) => (
                <option key={item.name} value={item.name}>
                  {item.name} · {item.protocol.toUpperCase()} · {listenerStatus(item).label}
                </option>
              ))}
            </select>
            {listeners.length === 0 ? (
              <p className="form-hint">请先在「监听管理」创建监听器，再回来构建载荷。</p>
            ) : null}
            <p className={listenerError ? "field-error is-visible" : "field-error"}>
              {listenerError ?? ""}
            </p>
          </div>

          <div className="field">
            <span className="field-label">Agent</span>
            <div className="proto-group" role="group" aria-label="Agent 类型">
              {AGENT_ORDER.map((value) => {
                const active = value === agent;
                // Phantom 依赖 Linux 工具链；在 Windows teamserver 上提前禁用
                const disabled = value === "phantom" && !phantomBuildable;
                return (
                  <button
                    key={value}
                    type="button"
                    className={active ? "proto-btn is-active" : "proto-btn"}
                    aria-pressed={active}
                    disabled={disabled}
                    title={
                      disabled ? "Phantom 需要在 Linux teamserver 上构建" : undefined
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
                  const disabled =
                    isRustAgent && value !== "exe"
                      ? true
                      : value === "raw" && arch === "x86";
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
              <input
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
              <p className={sleepError ? "field-error is-visible" : "field-error"}>
                {sleepError ?? ""}
              </p>
            </div>
            <div className="field">
              <label htmlFor="payloadAmsi">AMSI / ETW</label>
              <select
                id="payloadAmsi"
                value={amsi}
                onChange={(event) => setAmsi(event.target.value as typeof amsi)}
              >
                {AMSI_OPTIONS.map((option) => (
                  <option key={option.value || "default"} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
              {agent === "specter" ? (
                <p className="form-hint">
                  Specter 的硬件断点是线程级的：每次 execute-assembly 在当前工作线程安装
                  Dr0 / Dr1，执行结束即恢复；安装失败只记录警告，程序集继续执行。
                </p>
              ) : null}
            </div>
          </div>

          <p className="form-note">
            {phantomBuildable
              ? isRustAgent
                ? "Phantom / Specter 是 Rust agent，只产出 64 位 exe，架构与格式已锁定。"
                : "Demon / Archon 由 C/ASM 交叉编译，支持 x64 / x86 与 exe / dll / bin / staged / raw；raw 仅 x64。"
              : "当前 teamserver 不是 Linux 主机，Phantom 需要在 Linux 构建机（如 10.10.10.7）生成后导入。"}
          </p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button
              type="submit"
              className="btn btn-primary"
              disabled={submitting || listeners.length === 0}
            >
              {submitting ? "提交中…" : "开始构建"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}