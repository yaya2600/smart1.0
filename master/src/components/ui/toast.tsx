// 全局 Toast：右下角浮层，图标随语气变色。
// 逐段对照 pic/index.html 原型 toast（原型 body 第 528-533 行 + CSS 608-618 行）复刻：
//   success=绿（默认）、info=蓝，warn/error 预留；深色底 #0f1c30，右下角 20px/44px。
// 通过 ToastProvider + useToast() 在任意组件触发，2.8 秒自动消失。
import { createContext, useCallback, useContext, useRef, useState, type ReactNode } from "react";
import { IconCheck } from "../icons";

/** Toast 语气：success=成功（绿）、info=进展（蓝）、warn=注意（黄）、error=失败（红）。 */
export type ToastTone = "success" | "info" | "warn" | "error";

/** Toast 上下文：暴露 show(message, tone) 供业务组件调用。 */
const ToastContext = createContext<(message: string, tone?: ToastTone) => void>(() => undefined);

/** Toast 显示时长（毫秒），与原型 JS toast() 保持一致。 */
const TOAST_DURATION_MS = 2800;

export function ToastProvider({ children }: { children: ReactNode }) {
  // 当前文案；null 表示从未触发过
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

  return (
    <ToastContext.Provider value={show}>
      {children}
      <div
        className={visible ? "toast is-visible" : "toast"}
        data-tone={tone}
        role="status"
        aria-live="polite"
      >
        <span className="toast-icon" aria-hidden="true">
          <IconCheck className="i-14" />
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
