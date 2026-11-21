// 系统信息页：只读展示版本、进程路径、profile 摘要与存储占用。
//
// 数据只走 Tauri 命令 `server_paths` / `server_profile` / `server_reveal_profile`
// （类型与容错在 lib/systemInfoApi.ts），页面里没有 fetch / XHR / WebSocket。
// 版本号取 `APP_DISPLAY_VERSION`，与状态栏、关于页保持同一来源。
//
// 接口取不到的项一律显示占位符：数据库文件尚未落盘时字节数是 null，
// 不能显示成「0 B」，否则排障时会把「未知」当成「空库」。
//
// profile 摘要存在的意义：`.yaotl` 是纯文本，但决定载荷行为的那几行
// （AMSI/ETW 档位、休眠抖动、注入落点、AI 供应商）藏在嵌套块里，
// 不熟语法的人根本不知道该看哪。这里把它们摊平成一行一条，并在
// AMSI/ETW 一行直接写清三个档位的差别，省得再去翻代码。
import { useCallback, useEffect, useState } from "react";
import { Button } from "../components/ui/button";
import { IconInfo } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  EMPTY_PROFILE_SUMMARY,
  EMPTY_SYSTEM_INFO,
  profileSummary,
  revealProfile,
  systemInfo,
  type ProfileSummary,
  type SystemInfo as SystemInfoSnapshot,
} from "../lib/systemInfoApi";
import { formatBytes } from "../lib/payloadFormat";
import { APP_DISPLAY_VERSION } from "../lib/version";

/** 空值占位符：未知字段不渲染空白单元格。 */
const EMPTY_TEXT = "—";

/** 错误对象 → 可读文案；非 Error 的抛出值统一字符串化。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/**
 * AMSI/ETW 档位 → 一句人话。
 *
 * 重点是把「改了哪里、影响谁、会不会被发现」讲清楚：这三个档位不是
 * 二选一的关系，一个键同时管 AMSI 与 ETW 两处绕过。未知取值原样回显，
 * 让 profile 里的拼写错误在界面上暴露出来（后端对未知值按 none 处理）。
 */
function amsiText(mode: string | null): string {
  if (mode === null) {
    return "未配置：等效于关闭绕过（Specter 缺省就是 none）";
  }
  switch (mode) {
    case "hwbp":
      return "硬件断点（hwbp）：只在执行程序集的线程上装 Dr0/Dr1 拦一次，不动代码页";
    case "patch":
      return "内存补丁（patch）：改 amsi.dll 与 ntdll!EtwEventWrite 的入口字节，进程级长期有效";
    case "none":
      return "关闭（none）：不绕过，程序集一加载就会被查杀";
    // 两个 Havoc 旧写法仍被解析，回显时说明它们等价于什么，避免误判。
    case "Memory":
      return "Memory（旧写法，等同 patch）";
    case "Hardware breakpoints":
      return "Hardware breakpoints（旧写法，等同 hwbp）";
    default:
      return `未知取值「${mode}」：不会被识别，实际按 none 处理`;
  }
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

/** 数值 + 单位拼接；null 显示占位符，不把「未知」写成 0。 */
function withUnit(value: number | null, unit: string): string {
  return value === null ? EMPTY_TEXT : `${value} ${unit}`;
}

export function SystemInfo() {
  // 最近一次成功的快照；首屏用全空占位，避免渲染读到 undefined
  const [info, setInfo] = useState<SystemInfoSnapshot>(EMPTY_SYSTEM_INFO);
  // 生效中的 profile 摘要；与上面各自独立，互不阻断
  const [profile, setProfile] = useState<ProfileSummary>(EMPTY_PROFILE_SUMMARY);
  // 请求进行中：禁用刷新按钮，避免连点并发
  const [loading, setLoading] = useState(false);
  // 读取失败文案；null 表示最近一次请求全部成功
  const [error, setError] = useState<string | null>(null);
  // 手动刷新计数：挂载后由 effect 自动加载，点刷新时自增强制重发
  const [reload, setReload] = useState(0);
  // 全局 Toast：成功绿 / 失败红
  const toast = useToast();

  // 取数：挂载与刷新计数变化时重发；两条命令互相独立，一条失败不拖累另一条
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    Promise.allSettled([systemInfo(), profileSummary()])
      .then(([pathsResult, profileResult]) => {
        if (cancelled) return;
        const failures: string[] = [];
        if (pathsResult.status === "fulfilled") {
          setInfo(pathsResult.value);
        } else {
          failures.push(`路径快照读取失败：${errorText(pathsResult.reason)}`);
        }
        if (profileResult.status === "fulfilled") {
          setProfile(profileResult.value);
        } else {
          failures.push(`profile 摘要读取失败：${errorText(profileResult.reason)}`);
        }
        const message = failures.length > 0 ? failures.join("；") : null;
        setError(message);
        if (message !== null) toast(message, "error");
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

  // 打开所在目录：路径由后端按启动期装配的 profile_path 推导，前端不传参数
  const handleReveal = useCallback(() => {
    revealProfile()
      .then(() => {
        toast("已在文件管理器中打开 profile 目录", "success");
      })
      .catch((cause: unknown) => {
        toast(`打开目录失败：${errorText(cause)}`, "error");
      });
  }, [toast]);

  // 落点缺省时说明「没配」而不是留空，否则会被误读成「不需要注入」
  const spawnNote =
    profile.spawn64 === null && profile.spawn32 === null
      ? "未配置：profile 没写 Injection 段"
      : null;

  return (
    <section className="panel" aria-label="系统信息">
      {/* 面板头：标题 + 刷新 + 打开 profile 目录 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconInfo className="i-16" /> 系统信息
          </span>
        </div>
        <div className="panel-actions">
          <Button variant="soft" type="button" onClick={handleReveal}>
            打开 profile 目录
          </Button>
          <Button variant="soft" type="button" onClick={handleRefresh} disabled={loading}>
            {loading ? "读取中…" : "刷新"}
          </Button>
        </div>
      </div>

      {/* 读取失败：错误条常驻到下一次全部成功为止 */}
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
            <InfoRow label="Profile" value={info.profilePath ?? profile.path ?? EMPTY_TEXT} />
            <InfoRow label="数据库" value={info.databasePath ?? EMPTY_TEXT} />
            <InfoRow label="日志目录" value={info.logsDir ?? EMPTY_TEXT} />
            <InfoRow label="抓取目录" value={info.lootDir ?? EMPTY_TEXT} />
          </dl>
          <p className="system-note">
            Profile 是纯文本文件（`.yaotl`），用记事本即可打开；改动要重启 SmartLink 才生效。
          </p>
        </section>

        {/* Profile 摘要：只读，用来解释「这份 profile 到底设了什么」 */}
        <section className="system-group" aria-label="Profile 摘要">
          <h3 className="system-heading">Profile 摘要</h3>
          <dl className="info-grid">
            <InfoRow label="AMSI / ETW" value={amsiText(profile.amsiEtw)} />
            <InfoRow label="休眠 / 抖动" value={`${withUnit(profile.sleep, "秒")} / ${withUnit(profile.jitter, "%")}`} />
            <InfoRow label="注入落点 x64" value={profile.spawn64 ?? EMPTY_TEXT} />
            <InfoRow label="注入落点 x86" value={profile.spawn32 ?? EMPTY_TEXT} />
            <InfoRow
              label="AI 供应商"
              value={
                profile.aiConfigured
                  ? profile.aiProviders.length === 0
                    ? "已配置 Ai 段，但没有供应商条目"
                    : profile.aiProviders
                        .map((provider) => `${provider.label}（${provider.models.length} 个模型）`)
                        .join("、")
                  : "未配置 Ai 段"
              }
            />
            <InfoRow label="默认供应商" value={profile.aiDefaultProvider ?? EMPTY_TEXT} />
          </dl>
          <p className="system-note">
            AMSI / ETW 不是二选一：一个档位同时管这两处绕过，区别只在「改动时机、影响范围、是否留痕」。
            Specter 载荷固定走硬件断点（hwbp），装不上自动降级为内存补丁，不受这里影响。
          </p>
          {spawnNote !== null ? <p className="system-note">{spawnNote}</p> : null}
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
        <span>只读快照 · 路径与 profile 摘要均来自启动期装配</span>
      </footer>
    </section>
  );
}
