// 关于诊断页签：只读展示版本、进程路径与存储占用，并提供“打开数据目录”。
//
// 数据只走两条已有的 Tauri 命令：
// - `server_paths`（类型与容错在 lib/systemInfoApi.ts）取路径与数据库占用；
// - `server_reveal_data` 让系统文件管理器打开数据目录。
// 版本号取 `APP_DISPLAY_VERSION`，与状态栏保持同一来源。
//
// 已删掉旧 SystemInfo 页里的 profile 相关项：v2 单用户单进程，没有 operator
// 与团队配置，profile 只作为启动参数存在，不属于“关于诊断”。
//
// 接口取不到的项一律显示占位符：数据库文件尚未落盘时字节数是 null，
// 不能显示成「0 B」，否则排障时会把「未知」当成「空库」。
import { useCallback, useEffect, useState } from "react";
import { Button } from "../../components/ui/button";
import { useToast } from "../../components/ui/toast";
import { tauriInvoke } from "../../lib/apiClient";
import {
  EMPTY_SYSTEM_INFO,
  systemInfo,
  type SystemInfo as SystemInfoSnapshot,
} from "../../lib/systemInfoApi";
import { formatBytes } from "../../lib/payloadFormat";
import { APP_DISPLAY_VERSION } from "../../lib/version";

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

/** 关于诊断页签。 */
export function AboutTab() {
  // 最近一次成功的快照；首屏用全空占位，避免渲染读到 undefined
  const [info, setInfo] = useState<SystemInfoSnapshot>(EMPTY_SYSTEM_INFO);
  // 请求进行中：禁用刷新按钮，避免连点并发
  const [loading, setLoading] = useState(false);
  // 打开目录进行中：避免重复触发系统文件管理器
  const [revealing, setRevealing] = useState(false);
  // 读取失败文案；null 表示最近一次请求成功
  const [error, setError] = useState<string | null>(null);
  // 手动刷新计数：挂载后由 effect 自动加载，点刷新时自增强制重发
  const [reload, setReload] = useState(0);
  const toast = useToast();

  // 取数：挂载与刷新计数变化时重发；失败只更新错误条，不清空旧快照
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    systemInfo()
      .then((snapshot) => {
        if (cancelled) return;
        setInfo(snapshot);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        const message = `系统信息读取失败：${errorText(cause)}`;
        setError(message);
        toast(message, "error");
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

  /** 打开数据目录：交给系统文件管理器，成功只给一条绿色进展提示。 */
  const handleReveal = useCallback(async () => {
    setRevealing(true);
    try {
      await tauriInvoke<void>("server_reveal_data");
      toast("已打开数据目录", "info");
    } catch (cause: unknown) {
      toast(`打开数据目录失败：${errorText(cause)}`, "error");
    } finally {
      setRevealing(false);
    }
  }, [toast]);

  return (
    <>
      <div className="settings-pane-head">
        <h2 className="settings-pane-title">关于诊断</h2>
        <div className="panel-actions">
          <Button variant="soft" type="button" onClick={() => void handleReveal()} disabled={revealing}>
            {revealing ? "打开中…" : "打开数据目录"}
          </Button>
          <Button variant="soft" type="button" onClick={handleRefresh} disabled={loading}>
            {loading ? "读取中…" : "刷新"}
          </Button>
        </div>
      </div>

      {/* 读取失败：错误条常驻到下一次成功为止 */}
      {error !== null ? (
        <div className="settings-error" role="alert">
          {error}
        </div>
      ) : null}

      <div className="settings-pane-body">
        {/* 版本：与状态栏同源 */}
        <section className="system-group" aria-label="版本">
          <h3 className="system-heading">版本</h3>
          <dl className="info-grid">
            <InfoRow label="界面版本" value={APP_DISPLAY_VERSION} />
          </dl>
        </section>

        {/* 路径：数据库、日志、抓取目录 */}
        <section className="system-group" aria-label="进程路径">
          <h3 className="system-heading">进程路径</h3>
          <dl className="info-grid">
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
          <p className="system-note">
            大小取自文件系统元数据；显示 {EMPTY_TEXT} 表示文件尚未落盘或不可读。
          </p>
        </section>
      </div>

      <footer className="panel-foot">
        <span>只读快照 · 路径与存储占用均来自启动期装配</span>
      </footer>
    </>
  );
}