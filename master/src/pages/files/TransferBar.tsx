//! 传输动作条：上传 / 下载按钮与两条进度显示。
//!
//! 只渲染 `useFileTransfer` 给出的状态；取消上传已随 v2 命令面移除，
//! 因为 `agent_upload` 没有对应的中止命令，按钮留着只会骗用户。

import { IconDownload, IconUpload } from "../../components/icons.tsx";
import { Button } from "../../components/ui/button";
import { formatBytes } from "../../lib/payloadFormat.ts";
import type { TransferDirection, TransferProgress } from "./types.ts";

/** 总量未知时进度条画满：表示仍在接收，而不是 0% 卡住。 */
const UNKNOWN_TOTAL_PERCENT = 100;

/** 传输动作条的入参。 */
export interface TransferBarProps {
  /** 当前传输方向；空闲为 null。 */
  busy: TransferDirection | null;
  /** 上传按钮是否可用。 */
  canUpload: boolean;
  /** 下载按钮是否可用。 */
  canDownload: boolean;
  /** 上传百分比；空闲为 null。 */
  uploadPercent: number | null;
  /** 上传进度旁的文字说明。 */
  uploadLabel: string;
  /** 下载进度；没有事件时为 null。 */
  progress: TransferProgress | null;
  /** 触发上传。 */
  onUpload: () => void;
  /** 触发下载。 */
  onDownload: () => void;
}

/** 传输动作条。 */
export function TransferBar({
  busy,
  canUpload,
  canDownload,
  uploadPercent,
  uploadLabel,
  progress,
  onUpload,
  onDownload,
}: TransferBarProps) {
  return (
    <div className="files-actions">
      <Button variant="primary" type="button" onClick={onUpload} disabled={!canUpload}>
        <IconUpload className="i-14" />
        {busy === "upload" ? "上传中…" : "上传 →"}
      </Button>
      <Button variant="soft" type="button" onClick={onDownload} disabled={!canDownload}>
        <IconDownload className="i-14" />
        {busy === "download" ? "下载中…" : "← 下载"}
      </Button>

      {/* 上传进度：按文件个数推进，旁边显示当前文件名 */}
      {busy === "upload" && uploadPercent !== null ? (
        <div className="files-progress" role="status" aria-label="上传进度">
          <div className="files-progress-track">
            <div className="files-progress-fill" style={{ width: `${uploadPercent}%` }} />
          </div>
          <span className="files-progress-text mono">
            {uploadPercent}%{uploadLabel ? ` · ${uploadLabel}` : ""}
          </span>
        </div>
      ) : null}

      {/* 下载进度：由逐块写盘事件驱动，总大小未知时只显示已接收字节 */}
      {busy === "download" && progress ? (
        <div className="files-progress" role="status" aria-label="下载进度">
          <div className="files-progress-track">
            <div
              className={`files-progress-fill${progress.failed ? " is-failed" : ""}`}
              style={{
                width: `${progress.totalBytes > 0 ? progress.percent : UNKNOWN_TOTAL_PERCENT}%`,
              }}
            />
          </div>
          <span className="files-progress-text mono">
            {progress.totalBytes > 0
              ? `${progress.percent}% · ${formatBytes(progress.transferredBytes)} / ${formatBytes(progress.totalBytes)}`
              : `已接收 ${formatBytes(progress.transferredBytes)}`}
          </span>
        </div>
      ) : null}

      <span className="files-action-note">
        单击选中文件，Ctrl/⌘ 多选，Shift 连续选，双击进入目录；上传落到右侧当前目录，下载落到左侧当前目录。
      </span>
    </div>
  );
}
