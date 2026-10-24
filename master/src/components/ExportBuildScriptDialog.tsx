// 导出 Phantom 构建脚本弹窗：把当前监听器的回连参数固化成可在 Linux 构建机执行的脚本。
//
// 方案 B：正式 teamserver 只部署在本机，10.10.10.7 只做编译。脚本包含回连地址、
// ECDH 公钥和初始化密钥，属于敏感材料；界面必须把「chmod 600 + 构建后删除」
// 放在提交按钮之前显式提示，而不是只写在文档里。
import { useEffect, useState, type FormEvent } from "react";
import { IconClose, IconCode, IconWarning } from "./icons";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { isListenerRunning, listenerStatus, protocolLabel } from "../lib/listenerFormat";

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

  // Esc 关闭；导出中不响应，避免请求悬空
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !exporting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [exporting, onClose]);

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
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !exporting) onClose();
      }}
    >
      <div className="dialog" role="dialog" aria-modal="true" aria-labelledby="exportBuildScriptTitle">
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconCode className="i-16" />
            </span>
            <div>
              <h2 id="exportBuildScriptTitle">导出构建脚本</h2>
              <p>生成在 Linux 构建机执行的脚本，把监听器的回连参数固化进 Phantom。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭导出构建脚本"
            onClick={onClose}
            disabled={exporting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <div className="field">
            <label htmlFor="exportBuildScriptListener">
              监听器<span className="req">必填</span>
            </label>
            <select
              id="exportBuildScriptListener"
              value={listener}
              disabled={listeners.length === 0 || exporting}
              onChange={(event) => setListener(event.target.value)}
            >
              {listeners.length === 0 ? <option value="">暂无监听器</option> : null}
              {listeners.map((item) => (
                <option key={item.name} value={item.name}>
                  {item.name} · {protocolLabel(item.protocol)} · {listenerStatus(item).label}
                </option>
              ))}
            </select>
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
            <p className="import-plan-path">
              产物：target/x86_64-unknown-linux-musl/release/phantom
            </p>
            <p className="import-plan-warn">
              脚本包含 PHANTOM_INIT_SECRET 等敏感参数。只通过可信通道拷贝，构建完成后执行
              rm -f {scriptName} 删除；产物拷回本机后用「导入载荷」登记。
            </p>
          </div>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={exporting}>
              取消
            </button>
            <button
              type="submit"
              className="btn btn-primary"
              disabled={exporting || listeners.length === 0 || listener === "" || nonHttp}
            >
              {exporting ? "导出中…" : "导出脚本"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
