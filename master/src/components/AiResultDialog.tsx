// 外置结果查看弹窗：按句柄分页读取，只读展示。
//
// 句柄合法性由 Rust 侧 `ResultStore::read` 校验；本组件不把句柄拼成本地路径。
import { useCallback, useEffect, useState } from "react";
import { IconClose, IconFile, IconWarning } from "./icons";
import { approvalErrorInfo } from "../lib/aiApprovals";
import { readResult } from "../lib/aiCalls";
import type { ResultPage } from "../lib/aiCallTypes";

/** 弹窗入参。 */
export interface AiResultDialogProps {
  /** 结果句柄，必须以 `rc://result/` 开头。 */
  handle: string;
  /** 关闭弹窗。 */
  onClose: () => void;
}

/** 外置结果查看弹窗。 */
export function AiResultDialog({ handle, onClose }: AiResultDialogProps) {
  // 当前页；null 表示尚未读到
  const [page, setPage] = useState<ResultPage | null>(null);
  // 读取中
  const [loading, setLoading] = useState(true);
  // 错误说明
  const [error, setError] = useState<string | null>(null);

  /** 读取指定偏移的一页。 */
  const load = useCallback(
    async (offset: number) => {
      setLoading(true);
      try {
        const result = await readResult({ handle, offset });
        setPage(result);
        setError(null);
      } catch (caught) {
        setError(approvalErrorInfo(caught).message);
      } finally {
        setLoading(false);
      }
    },
    [handle],
  );

  // 打开即读第一页
  useEffect(() => {
    void load(0);
  }, [load]);

  // Esc 关闭
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  const reachedEnd = page === null || page.eof || page.next_offset >= page.total_bytes;

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        className="dialog ai-result-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="aiResultTitle"
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent">
              <IconFile className="i-16" />
            </span>
            <div>
              <h2 id="aiResultTitle">外置结果</h2>
              <p className="mono ai-result-handle" title={handle}>
                {handle}
              </p>
            </div>
          </div>
          <button type="button" className="icon-btn" aria-label="关闭" onClick={onClose}>
            <IconClose className="i-16" />
          </button>
        </div>

        {error !== null ? (
          <div className="ai-result-error" role="alert">
            <IconWarning className="i-14" />
            <span>{error}</span>
          </div>
        ) : null}

        <div className="ai-result-body">
          {loading ? (
            <p className="ai-result-placeholder">正在读取结果…</p>
          ) : page === null ? (
            <p className="ai-result-placeholder">没有可显示的内容。</p>
          ) : page.content.length === 0 ? (
            <p className="ai-result-placeholder">本页为空（可能已到末尾）。</p>
          ) : (
            <pre className="ai-result-content">{page.content}</pre>
          )}
        </div>

        <div className="ai-result-meta mono">
          {page === null
            ? "尚未读取"
            : `字节 ${page.offset}–${page.next_offset} / 共 ${page.total_bytes} · ${page.mode} · SHA-256 ${page.sha256.slice(0, 12)}…`}
        </div>

        <div className="dialog-foot on-border">
          <button type="button" className="btn btn-soft" onClick={onClose}>
            关闭
          </button>
          <button
            type="button"
            className="btn btn-primary"
            disabled={loading || reachedEnd}
            onClick={() => {
              if (page !== null) void load(page.next_offset);
            }}
          >
            {reachedEnd ? "已到末尾" : loading ? "读取中…" : "下一页"}
          </button>
        </div>
      </div>
    </div>
  );
}
