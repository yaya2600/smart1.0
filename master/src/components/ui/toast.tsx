// 全局 Toast：右下角浮层，图标形状 + 左侧 3px 语气条随语气变化。
// 三色规约（AGENTS.md）：info/success=绿（成功/进展）、warn=黄（注意不阻断）、error=红（失败），禁止第 4 色。
// 深色底 var(--toast-bg) 固定不变，只让图标与描边承担语气差异，避免弱提示和致命错误视觉同权。
// 通过 ToastProvider + useToast() 在任意组件触发，2.8 秒自动消失。
import { createContext, useCallback, useContext, useRef, useState, type ReactNode } from "react";
import { IconCheck, IconClose, IconInfo, IconWarning } from "../icons";

/** Toast 语气：success=成功（绿）、info=进展（绿）、warn=注意（黄）、error=失败（红）。 */
export type ToastTone = "success" | "info" | "warn" | "error";

/** 语气 → 图标：打勾=成功、信息圈=进展、感叹号=注意、叉号=失败；形状必须与语气同义。 */
const TONE_ICON: Record<ToastTone, typeof IconCheck> = {
  success: IconCheck,
  info: IconInfo,
  warn: IconWarning,
  error: IconClose,
};

/** Toast 上下文：暴露 show(message, tone) 供业务组件调用。 */
const ToastContext = createContext<(message: string, tone?: ToastTone) => void>(() => undefined);

/** Toast 显示时长（毫秒），与原型 JS toast() 保持一致。 */
const TOAST_DURATION_MS = 2800;

export function ToastProvider({ children }: { children: ReactNode }) {
  // 当前文案；空串表示从未触发过
  const [message, setMessage] = useState<string>("");
  // 当前语气，默认成功
  const [tone, setTone] = useState<ToastTone>("success");
  // 可见性：控制 .toast.is-visible 过渡
  const [visible, setVisible] = useState(false);
  // 上一次的定时器句柄，重复触发时先取消
  const timerRef = useRef<number | null>(null);

  const show = useCallback((next: string, nextTone: ToastTone = "success") => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
    }
    setMessage(next);
    setTone(nextTone);
    setVisible(true);
    timerRef.current = window.setTimeout(() => setVisible(false), TOAST_DURATION_MS);
  }, []);

  // 当前语气对应的图标组件；语气变化时图标随之切换
  const ToneIcon = TONE_ICON[tone];

  return (
    <ToastContext.Provider value={show}>
      {children}
      <div
        className={visible ? "toast is-visible" : "toast"}
        data-tone={tone}
        // 失败提示用 alert/assertive 立即播报，其余用 status/polite 不打断读屏
        role={tone === "error" ? "alert" : "status"}
        aria-live={tone === "error" ? "assertive" : "polite"}
      >
        <span className="toast-icon" aria-hidden="true">
          <ToneIcon className="i-14" />
        </span>
        <span>{message}</span>
      </div>
    </ToastContext.Provider>
  );
}

/** 业务侧使用：const toast = useToast(); toast("已保存", "success"); */
export function useToast() {
  return useContext(ToastContext);
}
