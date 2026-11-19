// 系统信息页：只读展示版本、进程路径与存储占用。
//
// 数据只走 Tauri 命令 `server_paths`（lib/systemInfoApi.ts 负责回执容错），
// 页面里没有 fetch / XHR / WebSocket。版本号取 `APP_DISPLAY_VERSION`，
// 与状态栏、关于页保持同一来源，不在这里另写一份。
//
// 接口取不到的项一律显示占位符：数据库文件尚未落盘时字节数是 null，
// 不能显示成「0 B」，否则排障时会把「未知」当成「空库」。
import { useCallback, useEffect, useState } from "react";
import { Button } from "../components/ui/button";
import { IconInfo } from "../components/icons";
import { useToast } from "../components/ui/toast";
import { EMPTY_SYSTEM_INFO, systemInfo, type SystemInfo as SystemInfoSnapshot } from "../lib/systemInfoApi";
import { formatBytes } from "../lib/payloadFormat";
import { APP_DISPLAY_VERSION } from "../lib/version";

/** 空值占位符：未知字段不渲染空白单元格。 */
const EMPTY_TEXT = "—";

/** 错误对象 → 可读文案；非 Error 的抛出值统一字符串化。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** 单条只读键值：标签 + 值，路径用等宽字体并允许折行。 */
function InfoRow({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt>{label}</dt>
      <dd className="mono system-value">{value}</dd>
    </>
  );
}

export function SystemInfo() {
  // 最近一次成功的快照；首屏用全空占位，避免渲染读到 undefined
  const [info, setInfo] = useState<SystemInfoSnapshot>(EMPTY_SYSTEM_INFO);
  // 请求进行中：禁用刷新按钮，避免连点并发
  const [loading, setLoading] = useState(false);
  // 读取失败文案；null 表示最近一次请求成功
  const [error, setError] = useState<string | null>(null);
  // 手动刷新计数：挂载后由 effect 自动加载，点刷新时自增强制重发
  const [reload, setReload] = useState(0);
  // 全局 Toast：进展蓝 / 失败红
  const toast = useToast();

  // 取数：挂载与刷新计数变化时重发；卸载后丢弃迟到回执
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    systemInfo()
      .then((snapshot) => {
        if (cancelled) return;
        setInfo(snapshot);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        const message = errorText(cause);
        setError(message);
        toast(`系统信息读取失败：${message}`, "error");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [reload, toast]);

  // 刷新：只抬计数，effect 统一负责重发与状态复位
  const handleRefresh = useCallback(() => {
    setReload((previous) => previous + 1);
  }, []);

  return (
    <section className="panel system-panel" aria-label="系统信息">
      {/* 面板头：标题 + 刷新 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconInfo className="i-16" /> 系统信息
          </span>
        </div>
        <div className="panel-actions">
          <Button variant="soft" type="button" onClick={handleRefresh} disabled={loading}>
            {loading ? "读取中…" : "刷新"}
          </Button>
        </div>
      </div>

      {/* 读取失败：错误条常驻到下一次成功为止 */}
      {error !== null ? (
        <div className="events-alert" role="alert">
          <span>系统信息读取失败：{error}</span>
        </div>
      ) : null}

      <div className="system-body">
        {/* 版本：与状态栏同源 */}
        <section className="system-group" aria-label="版本">
          <h3 className="system-heading">版本</h3>
          <dl className="info-grid">
            <InfoRow label="界面版本" value={APP_DISPLAY_VERSION} />
          </dl>
        </section>

        {/* 路径：profile、数据库、日志、抓取目录 */}
        <section className="system-group" aria-label="进程路径">
          <h3 className="system-heading">进程路径</h3>
          <dl className="info-grid">
            <InfoRow label="Profile" value={info.profilePath ?? EMPTY_TEXT} />
            <InfoRow label="数据库" value={info.databasePath ?? EMPTY_TEXT} />
            <InfoRow label="日志目录" value={info.logsDir ?? EMPTY_TEXT} />
            <InfoRow label="抓取目录" value={info.lootDir ?? EMPTY_TEXT} />
          </dl>
        </section>

        {/* 存储：数据库占用；null 表示文件尚未落盘 */}
        <section className="system-group" aria-label="存储">
          <h3 className="system-heading">存储</h3>
          <dl className="info-grid">
            <InfoRow label="数据库大小" value={formatBytes(info.databaseSizeBytes)} />
          </dl>
          <p className="system-note">大小取自文件系统元数据；显示 {EMPTY_TEXT} 表示文件尚未落盘或不可读。</p>
        </section>
      </div>

      <footer className="panel-foot">
        <span>只读快照 · 路径来自启动期装配</span>
      </footer>
    </section>
  );
}
