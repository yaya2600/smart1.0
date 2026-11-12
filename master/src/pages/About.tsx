// 关于页：展示版本、连接端点、服务端运行概况与 profile 摘要。
//
// profile 是只读快照（见 lib/profileTypes.ts）：本页只在挂载时请求一次，
// 不轮询、不提供刷新按钮，避免无意义的重复往返。
import { useEffect, useState } from "react";
import { IconInfo, IconShield, IconWarning } from "../components/icons";
import { apiGetJson, type ServerConnection } from "../lib/apiClient";
import { httpStatusMessage, parseHttpError } from "../lib/apiError";
import { formatUptime, parseEndpoint } from "../lib/connectionInfo";
import type { ApiProfileResponse } from "../lib/profileTypes";
import { APP_DISPLAY_VERSION } from "../lib/version";
import type { ServerStatus } from "../lib/useServerStatus";

/** teamserver 的 profile 只读接口路径。 */
const PROFILE_PATH = "/api/v1/profile";

/** profile 区块的加载状态：只有 ready 才渲染明细。 */
type ProfileState = "loading" | "ready" | "error";

/**
 * 进行中的 profile 请求：StrictMode 在开发环境会把 effect 执行两次，
 * 去重后同一地址只发一次请求。只在请求未结束时复用。
 */
let inFlightProfile: { url: string; promise: Promise<ApiProfileResponse> } | null = null;

/**
 * 发起一次 profile 读取；同一地址已有请求在飞时直接复用。
 *
 * @param baseUrl 当前生效的连接地址，用于区分不同 teamserver
 * @returns profile 响应
 */
function requestProfileOnce(baseUrl: string): Promise<ApiProfileResponse> {
  if (inFlightProfile && inFlightProfile.url === baseUrl) {
    return inFlightProfile.promise;
  }
  const promise = apiGetJson<ApiProfileResponse>(PROFILE_PATH);
  inFlightProfile = { url: baseUrl, promise };
  // 请求结束后释放，下一次进入关于页仍会重新读取（保证数据不过期）
  void promise.then(
    () => {
      if (inFlightProfile?.promise === promise) inFlightProfile = null;
    },
    () => {
      if (inFlightProfile?.promise === promise) inFlightProfile = null;
    },
  );
  return promise;
}

/** 关于页入参。 */
export interface AboutProps {
  /** 服务端实时状态快照 */
  status: ServerStatus;
  /** 当前生效的连接配置 */
  connection: ServerConnection;
}

/** 数值占位符：未连接时所有服务端计数都没有意义，不能显示成 0。 */
const NO_VALUE = "—";

/**
 * 把「在线才有意义」的数字转成展示文本。
 *
 * @param connected 是否已连接
 * @param value 服务端数字
 * @returns 在线时返回数字文本，否则返回占位符
 */
function onlineNumber(connected: boolean, value: number): string {
  return connected ? String(value) : NO_VALUE;
}

/** 关于页。 */
export function About({ status, connection }: AboutProps) {
  // profile 正文；null 表示尚未拿到或无权查看
  const [profile, setProfile] = useState<ApiProfileResponse | null>(null);
  // profile 区块状态
  const [profileState, setProfileState] = useState<ProfileState>("loading");
  // 非 403 的读取失败原因
  const [profileError, setProfileError] = useState<string | null>(null);

  useEffect(() => {
    // 切换连接后，旧请求的返回结果必须丢弃
    let cancelled = false;
    setProfile(null);
    setProfileError(null);
    setProfileState("loading");

    requestProfileOnce(connection.baseUrl).then(
      (data) => {
        if (cancelled) return;
        setProfile(data);
        setProfileState("ready");
      },
      (error: unknown) => {
        if (cancelled) return;
        const detail = parseHttpError(error);
        setProfileState("error");
        setProfileError(httpStatusMessage(detail.status) ?? detail.message);
      },
    );

    return () => {
      cancelled = true;
    };
  }, [connection.baseUrl]);

  // 端点信息与侧栏、状态栏共用同一套解析逻辑
  const endpoint = parseEndpoint(connection.baseUrl);
  // 连接三态：null=首轮探测中
  const online = status.connected === true;
  const pending = status.connected === null;
  const statusText = pending ? "连接中…" : online ? "已连接" : "未连接";
  const statusClass = online ? "is-online" : pending ? "is-pending" : "is-offline";
  // 延迟与运行时长只在连接成功时展示，避免显示上一轮的残留值
  const latencyText =
    online && status.latencyMs !== null ? `${status.latencyMs} ms` : NO_VALUE;
  const uptimeText = online ? formatUptime(status.uptimeSecs) : NO_VALUE;
  // 数据库与健康检查状态由 teamserver 提供；失败探测后保留上一次快照，
  // 但「未连接」时仍用占位符，避免把旧值当成当前状态。
  const databaseText = online && status.database ? status.database : NO_VALUE;
  const healthText = online && status.healthStatus ? status.healthStatus : NO_VALUE;
  // 仅有子系统采集失败时需要提示；全部正常时不占版面
  const hasAlerts = online && status.subsystemErrors.length > 0;

  return (
    <section className="panel settings-panel about-panel" aria-label="关于">
      <div className="panel-head">
        <span className="panel-title">
          <IconInfo className="i-16" />
          关于 Smart C2
        </span>
        <div className="panel-actions">
          <span className={`settings-status ${statusClass}`}>
            <IconShield className="i-12" />
            {statusText}
          </span>
        </div>
      </div>

      <div className="settings-body">
        <div className="settings-grid">
          {/* 左卡：本机看到的连接与运行概况 */}
          <section className="settings-card">
            <div className="settings-card-head">
              <h3>运行概况</h3>
              <p>版本来自前端常量，其余数字全部取自 teamserver 的 /api/v1/health 实时探测。</p>
            </div>

            <dl className="settings-facts">
              <div>
                <dt>产品版本</dt>
                <dd className="mono">{APP_DISPLAY_VERSION}</dd>
              </div>
              <div>
                <dt>连接地址</dt>
                <dd className="mono">{connection.baseUrl}</dd>
              </div>
              <div>
                <dt>协议</dt>
                <dd>{endpoint.tag}</dd>
              </div>
              <div>
                <dt>往返延迟</dt>
                <dd className="mono">{latencyText}</dd>
              </div>
              <div>
                <dt>运行时长</dt>
                <dd className="mono">{uptimeText}</dd>
              </div>
              <div>
                <dt>数据库</dt>
                <dd>{databaseText}</dd>
              </div>
              <div>
                <dt>健康状态</dt>
                <dd>{healthText}</dd>
              </div>
              <div>
                <dt>Agent（活跃 / 总数）</dt>
                <dd className="mono">
                  {onlineNumber(online, status.agentsActive)} / {onlineNumber(online, status.agentsTotal)}
                </dd>
              </div>
              <div>
                <dt>监听器（运行 / 总数）</dt>
                <dd className="mono">
                  {onlineNumber(online, status.listenersRunning)} / {onlineNumber(online, status.listenersTotal)}
                </dd>
              </div>
            </dl>

            {/* 最近一次健康探测失败原因：与设置页保持同样的红色提示样式 */}
            {status.error ? (
              <p className="settings-error" title={status.error}>
                {status.error}
              </p>
            ) : null}
          </section>

          {/* 右卡：profile 摘要 */}
          <section className="settings-card">
            <div className="settings-card-head">
              <h3>Teamserver 配置</h3>
              <p>只读快照，只在进入本页时读取一次，没有刷新按钮。</p>
            </div>

            {profileState === "loading" ? <p className="form-note">正在读取 profile…</p> : null}

            {profileState === "error" && profileError ? (
              <p className="settings-error" title={profileError}>
                {profileError}
              </p>
            ) : null}

            {profileState === "ready" && profile ? (
              <dl className="settings-facts">
                <div>
                  <dt>profile 路径</dt>
                  <dd className="mono">{profile.path}</dd>
                </div>
                <div>
                  <dt>绑定地址</dt>
                  <dd className="mono">
                    {profile.host}:{profile.port}
                  </dd>
                </div>
                <div>
                  <dt>默认睡眠 / 抖动</dt>
                  <dd className="mono">
                    {profile.demon.sleep === null ? "未配置" : `${profile.demon.sleep} 秒`} /{" "}
                    {profile.demon.jitter === null ? "未配置" : `${profile.demon.jitter}%`}
                  </dd>
                </div>
                <div>
                  <dt>监听器配置</dt>
                  <dd className="mono">HTTP {profile.listeners.http.length}</dd>
                </div>
              </dl>
            ) : null}
          </section>

          {/* 子系统告警与不健康插件：只有存在问题时才占一整行 */}
          {hasAlerts ? (
            <section className="settings-card about-wide">
              <div className="settings-card-head">
                <h3>运行告警</h3>
                <p>来自最近一次健康快照；修复后可返回本页重新进入以刷新。</p>
              </div>

              {status.subsystemErrors.length > 0 ? (
                <ul className="about-alert-list">
                  {status.subsystemErrors.map((item) => (
                    <li key={`${item.subsystem}:${item.message}`}>
                      <IconWarning className="i-14" />
                      <span className="mono about-alert-key">{item.subsystem}</span>
                      <span>{item.message}</span>
                    </li>
                  ))}
                </ul>
              ) : null}

            </section>
          ) : null}
        </div>
      </div>

      <footer className="panel-foot">
        <span>关于页只读取一次 profile，不做重复请求。</span>
        <span className="foot-meta">
          <span>{APP_DISPLAY_VERSION}</span>
          <span className="foot-sep" aria-hidden="true" />
          <span>只读页面</span>
        </span>
      </footer>
    </section>
  );
}