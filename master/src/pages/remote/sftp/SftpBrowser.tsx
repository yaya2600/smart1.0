// SFTP 文件浏览器：工具栏 + 路径面包屑 + 文件列表 + 传输进度。
// 所有远端动作经 SftpController（内部 CMD + call），本组件不出现 fetch / XHR / WebSocket。
import { useMemo, useState } from "react";
import {
  ArrowUp,
  ChevronRight,
  File as FileIcon,
  Folder,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
  Upload,
} from "lucide-react";
import { Button } from "../../../components/ui/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "../../../components/ui/table";
import { formatBytes } from "../../../lib/payloadFormat";
import type { SftpController } from "./useSftp";
import { SftpDialogs, type SftpDialogMode } from "./SftpDialogs";

/** 空单元格占位：与全站一致。 */
const EMPTY_CELL = "—";

/** 远端修改时刻 → 本地时间文案；0 表示后端没给时间戳。 */
function formatModified(unixMs: number): string {
  if (!Number.isFinite(unixMs) || unixMs <= 0) return EMPTY_CELL;
  return new Date(unixMs).toLocaleString("zh-CN", { hour12: false });
}

/**
 * 文件浏览器主体。
 * @param controller useSftp 返回的状态机；会话切换由上层重建组件负责
 */
export function SftpBrowser({ controller }: { controller: SftpController }) {
  /** 弹窗模式：新建 / 重命名 / 删除 / 编辑同一时刻最多一个。 */
  const [dialog, setDialog] = useState<SftpDialogMode>(null);

  const selected = controller.entries.find((entry) => entry.path === controller.selectedPath) ?? null;

  /** 面包屑："/" + 逐级累计路径；点击任意一级直接跳转。 */
  const crumbs = useMemo(() => {
    const items = [{ label: "/", path: "/" }];
    let acc = "";
    for (const segment of controller.path.split("/").filter(Boolean)) {
      acc += `/${segment}`;
      items.push({ label: segment, path: acc });
    }
    return items;
  }, [controller.path]);

  const percent =
    controller.progress === null
      ? 0
      : controller.progress.total > 0
        ? Math.min(100, Math.round((controller.progress.done / controller.progress.total) * 100))
        : 100;

  return (
    <div className="sftp-root">
      <div className="sftp-toolbar">
        <Button size="sm" variant="soft" onClick={() => void controller.refresh()} disabled={controller.loading}>
          <RefreshCw className="size-3.5" />
          刷新
        </Button>
        <Button
          size="sm"
          variant="soft"
          onClick={controller.goUp}
          disabled={controller.loading || controller.path === "/"}
        >
          <ArrowUp className="size-3.5" />
          上级
        </Button>
        <Button size="sm" variant="ghost" onClick={() => setDialog("mkdir")}>
          <Plus className="size-3.5" />
          新建目录
        </Button>
        <Button size="sm" variant="ghost" onClick={() => setDialog("rename")} disabled={!selected}>
          <Pencil className="size-3.5" />
          重命名
        </Button>
        <Button
          size="sm"
          variant="ghost"
          onClick={() => setDialog("edit")}
          disabled={!selected || selected.isDir}
        >
          <FileIcon className="size-3.5" />
          编辑
        </Button>
        <Button
          size="sm"
          variant="danger-soft"
          onClick={() => setDialog("delete")}
          disabled={!selected}
        >
          <Trash2 className="size-3.5" />
          删除
        </Button>
        <span className="sftp-upload-wrap" title="需安装 @tauri-apps/plugin-dialog 后才能选择本地文件">
          <Button size="sm" variant="ghost" disabled>
            <Upload className="size-3.5" />
            上传
          </Button>
        </span>
      </div>

      <div className="sftp-crumbs" aria-label="当前路径">
        {crumbs.map((crumb, index) => (
          <span className="sftp-crumb" key={crumb.path}>
            {index > 0 && <ChevronRight className="sftp-crumb-sep" aria-hidden="true" />}
            <Button
              size="sm"
              variant="link"
              className="sftp-crumb-btn"
              onClick={() => void controller.refresh(crumb.path)}
            >
              {crumb.label}
            </Button>
          </span>
        ))}
      </div>

      <div className="sftp-body">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>名称</TableHead>
              <TableHead className="sftp-num">大小</TableHead>
              <TableHead>修改时间</TableHead>
              <TableHead>类型</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {controller.entries.map((entry) => (
              <TableRow
                key={entry.path}
                className="sftp-row"
                data-state={entry.path === controller.selectedPath ? "selected" : undefined}
                onClick={() => controller.select(entry)}
                onDoubleClick={() => controller.enter(entry)}
              >
                <TableCell>
                  <span className="sftp-name">
                    {entry.isDir ? (
                      <Folder className="sftp-icon" aria-hidden="true" />
                    ) : (
                      <FileIcon className="sftp-icon" aria-hidden="true" />
                    )}
                    {entry.name}
                  </span>
                </TableCell>
                <TableCell className="sftp-num">
                  {entry.isDir ? EMPTY_CELL : formatBytes(entry.size)}
                </TableCell>
                <TableCell>{formatModified(entry.modifiedUnixMs)}</TableCell>
                <TableCell>{entry.isDir ? "目录" : "文件"}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
        {controller.entries.length === 0 && (
          <p className="sftp-empty">{controller.loading ? "正在读取目录…" : "当前目录为空"}</p>
        )}
      </div>

      {controller.progress && (
        <div className="sftp-progress" role="status" aria-live="polite">
          <span className="sftp-progress-text">
            已传 {formatBytes(controller.progress.done)} / 总{" "}
            {formatBytes(controller.progress.total)}（{percent}%）
          </span>
          <div className="sftp-progress-track">
            <div className="sftp-progress-fill" style={{ width: `${percent}%` }} />
          </div>
          <Button size="sm" variant="ghost" disabled title="本轮不支持取消传输">
            取消
          </Button>
        </div>
      )}

      <SftpDialogs
        controller={controller}
        selected={selected}
        mode={dialog}
        onClose={() => setDialog(null)}
      />
    </div>
  );
}