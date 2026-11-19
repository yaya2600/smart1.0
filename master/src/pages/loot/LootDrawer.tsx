// 抓取结果详情抽屉：正文预览 + 另存到下载。
//
// 正文读取链路：loot_get_base64（裸 base64）→ base64ToBytes → 按类型分三路：
// - 图片类（kind=screenshot 或图片扩展名）：Blob + createObjectURL，卸载/切条时必须 revoke；
// - 文本类（kind 或扩展名命中，或字节看起来像文本）：textPreview 截断预览；
// - 其余：hexPreview 十六进制兜底，避免把二进制塞进 <pre> 撑爆布局。
import { useEffect, useRef, useState } from "react";
import { Button } from "../../components/ui/button";
import { IconClose, IconDownload } from "../../components/icons";
import { useToast } from "../../components/ui/toast";
import { lootSaveToDownload, lootGetBase64 } from "../../lib/commands";
import {
  DEFAULT_TEXT_PREVIEW_BYTES,
  bytesLookLikeText,
  hexPreview,
  isImageLike,
  isTextLike,
  kindLabel,
  lootFileName,
  textPreview,
  type LootItem,
} from "../../lib/lootApi";
import { formatBytes } from "../../lib/payloadFormat";
import { imageMimeFromBase64 } from "../../lib/screenSnapshot";
import { formatDateTime } from "../../lib/timeFormat";
import { base64ToBytes } from "./decode";
import { errorText } from "./lootView";

/** 预览形态：图片 / 文本 / 十六进制兜底。 */
type PreviewKind = "image" | "text" | "hex";

/** 已解析好的预览数据，全部由 effect 一次性写入。 */
interface PreviewState {
  /** 渲染分支 */
  kind: PreviewKind;
  /** 文本或十六进制内容；图片分支为空串 */
  content: string;
  /** 图片 object URL；文本 / 十六进制分支为 null */
  url: string | null;
  /** 原始字节数，用于判断文本是否被截断 */
  byteCount: number;
}

/** 组件入参。 */
export interface LootDrawerProps {
  /** 当前展开的 loot 条目 */
  item: LootItem;
  /** 关闭抽屉 */
  onClose: () => void;
}

/** 抓取结果详情抽屉。 */
export function LootDrawer({ item, onClose }: LootDrawerProps) {
  // 预览数据；null 表示还在读取
  const [preview, setPreview] = useState<PreviewState | null>(null);
  // 读取失败文案
  const [error, setError] = useState<string | null>(null);
  // 另存进行中：防止连点重复落盘
  const [saving, setSaving] = useState(false);
  // 关闭按钮焦点引用：抽屉打开后把焦点移进来
  const closeBtn = useRef<HTMLButtonElement>(null);
  // 全局 Toast：成功绿 / 失败红
  const toast = useToast();

  // 打开即聚焦关闭按钮，Esc 可直接退出。
  useEffect(() => {
    closeBtn.current?.focus();
  }, [item.id]);

  // Esc 关闭：监听挂在 window，抽屉卸载时移除。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  // 拉取并解析正文。依赖 item.id：切换条目时旧请求靠 cancelled 丢弃，
  // 已创建的 object URL 在清理函数里 revoke，避免内存泄漏。
  useEffect(() => {
    let cancelled = false;
    let objectUrl: string | null = null;
    setPreview(null);
    setError(null);

    const run = async () => {
      try {
        // Rust 端返回裸 base64；防御性判型，避免异常形状直接进解码器。
        const raw = await lootGetBase64<unknown>(item.id);
        if (cancelled) return;
        const base64 = typeof raw === "string" ? raw : "";
        const bytes = base64ToBytes(base64);

        if (bytes.length === 0) {
          setPreview({ kind: "hex", content: "", url: null, byteCount: 0 });
          return;
        }

        if (isImageLike(item)) {
          // mime 判定需要用去掉空白的 base64 头，服务端分块缓存可能带换行。
          const mime = imageMimeFromBase64(base64.trim());
          if (mime !== "application/octet-stream") {
            objectUrl = URL.createObjectURL(new Blob([bytes], { type: mime }));
            setPreview({ kind: "image", content: "", url: objectUrl, byteCount: bytes.length });
            return;
          }
        }

        if (isTextLike(item) || bytesLookLikeText(bytes)) {
          setPreview({
            kind: "text",
            content: textPreview(bytes),
            url: null,
            byteCount: bytes.length,
          });
          return;
        }

        setPreview({ kind: "hex", content: hexPreview(bytes), url: null, byteCount: bytes.length });
      } catch (cause) {
        if (!cancelled) setError(errorText(cause));
      }
    };

    void run();
    return () => {
      cancelled = true;
      if (objectUrl !== null) URL.revokeObjectURL(objectUrl);
    };
  }, [item]);

  /** 另存到系统下载目录；返回绝对路径后提示用户。 */
  const handleSave = async () => {
    setSaving(true);
    try {
      const saved = await lootSaveToDownload<unknown>(item.id, lootFileName(item));
      const path = typeof saved === "string" && saved !== "" ? saved : "下载目录";
      toast(`已保存到 ${path}`, "success");
    } catch (cause) {
      toast(`另存失败：${errorText(cause)}`, "error");
    } finally {
      setSaving(false);
    }
  };

  // 文本被截断时给一行提示，避免用户误以为文件只有 4 KB。
  const truncated = preview !== null && preview.byteCount > DEFAULT_TEXT_PREVIEW_BYTES;

  return (
    <div className="overlay drawer-overlay is-open" aria-hidden="false">
      {/* 点击遮罩关闭 */}
      <div className="drawer-scrim" onClick={onClose} />
      <aside className="drawer loot-drawer" role="dialog" aria-modal="true" aria-labelledby="lootDrawerTitle">
        <header className="drawer-head">
          <div className="drawer-title-wrap">
            <div className="drawer-title-line">
              <span className="status-dot" aria-hidden="true" />
              <h2 id="lootDrawerTitle" title={item.name}>
                {item.name}
              </h2>
              <span className="status-pill is-active">{kindLabel(item.kind)}</span>
            </div>
            <p className="drawer-sub">
              <span className="mono">{item.agentId}</span>
              <span className="drawer-sub-sep">·</span>
              <span>抓取结果 #{item.id}</span>
            </p>
          </div>
          <Button variant="ghost" size="icon" ref={closeBtn} aria-label="关闭抓取结果详情" onClick={onClose}>
            <IconClose className="i-16" />
          </Button>
        </header>

        <div className="drawer-body">
          {/* 索引信息：来自 loot_list 的元数据，不触发正文读取 */}
          <section className="drawer-section">
            <h3>抓取信息</h3>
            <dl className="info-grid">
              <div>
                <dt>ID</dt>
                <dd className="mono">{item.id}</dd>
              </div>
              <div>
                <dt>Agent</dt>
                <dd className="mono">{item.agentId}</dd>
              </div>
              <div>
                <dt>类型</dt>
                <dd>{kindLabel(item.kind)}</dd>
              </div>
              <div>
                <dt>大小</dt>
                <dd className="mono">{formatBytes(item.sizeBytes)}</dd>
              </div>
              <div>
                <dt>抓取时间</dt>
                <dd className="mono">{formatDateTime(item.capturedAt)}</dd>
              </div>
              <div>
                <dt>来源任务</dt>
                <dd className="mono">{item.taskId ?? "—"}</dd>
              </div>
              <div>
                <dt>文件路径</dt>
                <dd className="mono">{item.filePath || "—"}</dd>
              </div>
              <div>
                <dt>存储路径</dt>
                <dd className="mono">{item.storagePath ?? "—"}</dd>
              </div>
            </dl>
          </section>

          {/* 正文预览：图片 / 文本 / 十六进制三选一 */}
          <section className="drawer-section">
            <h3>正文预览</h3>
            {error !== null ? (
              <p className="loot-preview-hint is-error">读取失败：{error}</p>
            ) : preview === null ? (
              <p className="loot-preview-hint">正在读取正文…</p>
            ) : preview.byteCount === 0 ? (
              <p className="loot-preview-hint">该条记录没有正文（可能只有元数据或已清理）。</p>
            ) : preview.kind === "image" && preview.url !== null ? (
              <img className="loot-preview-image" src={preview.url} alt={item.name} />
            ) : preview.kind === "text" ? (
              <>
                <pre className="loot-preview-text mono">{preview.content}</pre>
                {truncated ? (
                  <p className="loot-preview-hint">
                    仅显示前 {formatBytes(DEFAULT_TEXT_PREVIEW_BYTES)}，完整内容请另存。
                  </p>
                ) : null}
              </>
            ) : (
              <>
                <pre className="loot-preview-text loot-preview-hex mono">{preview.content}</pre>
                <p className="loot-preview-hint">二进制内容，按十六进制预览（最多前 512 字节）。</p>
              </>
            )}
          </section>

          {/* 落盘操作：始终可用，服务端自己决定从内联还是缓存读 */}
          <section className="drawer-section">
            <h3>操作</h3>
            <button
              type="button"
              className="action-primary"
              onClick={() => void handleSave()}
              disabled={saving}
            >
              <IconDownload className="i-14" />
              {saving ? "正在另存…" : "另存到下载"}
            </button>
          </section>
        </div>
      </aside>
    </div>
  );
}
