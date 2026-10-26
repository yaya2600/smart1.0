// 系统设置页：读写 teamserver 连接配置，并在保存前做一次真实探测。
//
// 设计要点：
// - 「测试连接」走独立 Rust 命令 `probe_connection`，不改变当前生效配置；
// - 「保存并重连」先写 Rust 托管状态（api_get 立即生效），再写 localStorage；
// - 所有校验规则抽在 lib/connectionForm.ts，页面只负责展示。
import { useState, type FormEvent } from "react";
import { IconCheck, IconShield, IconSliders, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  applyConnection,
  fetchServerFingerprint,
  probeConnection,
  saveConnection,
  type ProbeResult,
  type ServerConnection,
} from "../lib/apiClient";
import {
  describeProbeResult,
  validateConnection,
  type ConnectionField,
} from "../lib/connectionForm";
import { formatUptime, parseEndpoint } from "../lib/connectionInfo";
import type { ServerStatus } from "../lib/useServerStatus";

/** 设置页入参。 */
export interface SettingsProps {
  /** App 持有的当前生效连接 */
  connection: ServerConnection;
  /** 服务端实时状态，用于右侧摘要 */
  status: ServerStatus;
  /** 保存成功后回写 App state */
  onSaved: (connection: ServerConnection) => void;
  /** 保存后立刻重新探测，不等 8 秒轮询 */
  onRefreshStatus: () => void;
}

/** 表单字段错误：字段 + 中文提示。 */
interface FieldError {
  /** 出错的字段 */
  field: ConnectionField;
  /** 可直接展示的提示 */
  message: string;
}

/** 系统设置页。 */
export function Settings({ connection, status, onSaved, onRefreshStatus }: SettingsProps) {
  const toast = useToast();
  // 地址输入值
  const [baseUrl, setBaseUrl] = useState(connection.baseUrl);
  // API Key 输入值
  const [apiKey, setApiKey] = useState(connection.apiKey);
  // 叶子证书 SHA-256 指纹；空串表示按系统 CA 校验
  const [certFingerprint, setCertFingerprint] = useState(connection.certFingerprint);
  // 是否明文显示 API Key
  const [showKey, setShowKey] = useState(false);
  // 探测进行中
  const [testing, setTesting] = useState(false);
  // 读取服务器证书指纹进行中
  const [fetchingFingerprint, setFetchingFingerprint] = useState(false);
  // 保存进行中
  const [saving, setSaving] = useState(false);
  // 字段错误
  const [fieldError, setFieldError] = useState<FieldError | null>(null);
  // 最近一次探测结果
  const [probe, setProbe] = useState<ProbeResult | null>(null);

  // 当前输入端点的解析结果：地址还没填完时 parseEndpoint 会回落为原样展示
  const endpoint = parseEndpoint(baseUrl.trim() || connection.baseUrl);
  // 当前生效配置的状态文案
  const online = status.connected === true;
  const pending = status.connected === null;
  const statusText = pending ? "连接中…" : online ? "已连接" : "未连接";

  /** 校验当前表单；失败时写入字段错误并返回 null。 */
  const checkedInput = () => {
    const result = validateConnection({ baseUrl, apiKey, certFingerprint });
    if (!result.ok) {
      setFieldError({ field: result.field, message: result.error });
      return null;
    }
    setFieldError(null);
    return result.value;
  };

  /** 测试连接：只探测，不保存。 */
  const handleTest = async () => {
    const input = checkedInput();
    if (!input) return;
    setTesting(true);
    setProbe(null);
    try {
      setProbe(await probeConnection(input));
    } catch (error) {
      // Tauri 命令本身失败（例如未在窗口内运行）也按探测失败展示
      setProbe({
        ok: false,
        status: 0,
        latencyMs: 0,
        message: error instanceof Error ? error.message : String(error),
        suggestedFingerprint: null,
      });
    } finally {
      setTesting(false);
    }
  };

  /**
   * 读取服务器证书指纹：只建立一次 TLS 握手取叶子证书，不发送业务请求。
   *
   * 自签 teamserver 首次配置时系统 CA 必然校验失败；让用户登录 VPS 手工
   * openssl 既慢又容易贴错，这里直接读回服务器指纹供其确认。
   */
  const handleFetchFingerprint = async () => {
    const url = baseUrl.trim();
    if (!url) {
      setFieldError({ field: "baseUrl", message: "请先填写 teamserver 地址" });
      return;
    }
    setFetchingFingerprint(true);
    try {
      const fingerprint = await fetchServerFingerprint(url);
      setCertFingerprint(fingerprint);
      if (fieldError?.field === "fingerprint") setFieldError(null);
      toast("已读取服务器证书指纹，请确认后点击「保存并重连」", "success");
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      toast(`读取证书指纹失败：${message}`, "error");
    } finally {
      setFetchingFingerprint(false);
    }
  };

  /** 保存并重连：写入 Rust 托管状态与 localStorage，然后刷新状态。 */
  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (saving) return;
    const input = checkedInput();
    if (!input) return;
    setSaving(true);
    try {
      // 先写 Rust：下一次 api_get 立即使用新地址与 key
      await applyConnection(input);
      // 再写 localStorage：下次启动时前端仍能读到这份配置
      saveConnection(input);
      onSaved(input);
      setProbe(null);
      toast("连接配置已保存，正在重新连接", "success");
      onRefreshStatus();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      toast(`保存失败：${message}`, "error");
    } finally {
      setSaving(false);
    }
  };

  /** 恢复为当前生效配置。 */
  const handleReset = () => {
    setBaseUrl(connection.baseUrl);
    setApiKey(connection.apiKey);
    setCertFingerprint(connection.certFingerprint);
    setFieldError(null);
    setProbe(null);
  };

  const urlError = fieldError?.field === "baseUrl" ? fieldError.message : undefined;
  const keyError = fieldError?.field === "apiKey" ? fieldError.message : undefined;
  const fingerprintError =
    fieldError?.field === "fingerprint" ? fieldError.message : undefined;

  return (
    <section className="panel settings-panel" aria-label="系统设置">
      <div className="panel-head">
        <span className="panel-title">
          <IconSliders className="i-16" />
          系统设置
        </span>
        <div className="panel-actions">
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void handleTest()}
            disabled={testing || saving}
          >
            {testing ? "测试中…" : "测试连接"}
          </button>
          <button
            type="button"
            className="btn btn-ghost"
            onClick={handleReset}
            disabled={testing || saving}
          >
            恢复当前值
          </button>
        </div>
      </div>

      <div className="settings-body">
        <div className="settings-grid">
          {/* 左栏：连接表单 */}
          <form className="settings-card" onSubmit={(event) => void handleSubmit(event)} noValidate>
            <div className="settings-card-head">
              <h3>连接配置</h3>
              <p>master 通过 REST + WebSocket 连接独立的 teamserver 进程。</p>
            </div>

            <div className="settings-fields">
              <div className="field">
                <label htmlFor="settingsBaseUrl">teamserver 地址</label>
                <input
                  id="settingsBaseUrl"
                  className={["mono", urlError ? "is-invalid" : ""].filter(Boolean).join(" ")}
                  value={baseUrl}
                  placeholder="https://127.0.0.1:50000"
                  autoComplete="off"
                  spellCheck={false}
                  aria-invalid={urlError ? "true" : undefined}
                  onChange={(event) => {
                    setBaseUrl(event.target.value);
                    if (fieldError?.field === "baseUrl") setFieldError(null);
                  }}
                />
                <p className={urlError ? "field-error is-visible" : "field-error"}>{urlError ?? ""}</p>
                {!urlError ? (
                  <p className="form-hint">
                    当前解析：{endpoint.tag} · {endpoint.host}
                    {endpoint.port ? `:${endpoint.port}` : ""}
                  </p>
                ) : null}
              </div>

              <div className="field">
                <label htmlFor="settingsApiKey">API Key</label>
                <div className="settings-key-row">
                  <input
                    id="settingsApiKey"
                    className={["mono", keyError ? "is-invalid" : ""].filter(Boolean).join(" ")}
                    type={showKey ? "text" : "password"}
                    value={apiKey}
                    placeholder="changeme-api-key"
                    autoComplete="off"
                    spellCheck={false}
                    aria-invalid={keyError ? "true" : undefined}
                    onChange={(event) => {
                      setApiKey(event.target.value);
                      if (fieldError?.field === "apiKey") setFieldError(null);
                    }}
                  />
                  <button
                    type="button"
                    className="btn btn-soft settings-key-toggle"
                    onClick={() => setShowKey((prev) => !prev)}
                  >
                    {showKey ? "隐藏" : "显示"}
                  </button>
                </div>
                <p className={keyError ? "field-error is-visible" : "field-error"}>{keyError ?? ""}</p>
                {!keyError ? (
                  <p className="form-hint">来自 profile 的 Api 块，请求时放入 x-api-key 头。</p>
                ) : null}
              </div>

              <div className="field">
                <label htmlFor="settingsCertFingerprint">证书 SHA-256 指纹（可选）</label>
                <input
                  id="settingsCertFingerprint"
                  className={["mono", fingerprintError ? "is-invalid" : ""]
                    .filter(Boolean)
                    .join(" ")}
                  value={certFingerprint}
                  placeholder="C7:F7:8C:D4:...（留空则按系统 CA 校验）"
                  autoComplete="off"
                  spellCheck={false}
                  aria-invalid={fingerprintError ? "true" : undefined}
                  onChange={(event) => {
                    setCertFingerprint(event.target.value);
                    if (fieldError?.field === "fingerprint") setFieldError(null);
                  }}
                />
                <p className={fingerprintError ? "field-error is-visible" : "field-error"}>
                  {fingerprintError ?? ""}
                </p>
                {!fingerprintError ? (
                  <p className="form-hint">
                    自签证书必须填写叶子证书指纹；可直接点下方「读取服务器指纹」，
                    或从 {" "}
                    <code>openssl x509 -fingerprint -sha256 -noout -in cert.pem</code>{" "}
                    获取，允许带冒号。
                  </p>
                ) : null}
                <button
                  type="button"
                  className="btn btn-ghost"
                  disabled={fetchingFingerprint || testing || saving}
                  onClick={handleFetchFingerprint}
                >
                  {fetchingFingerprint ? "读取中…" : "读取服务器指纹"}
                </button>
              </div>
            </div>

            {/* 探测结果：成功绿色、失败红色，不用 Toast，避免结果一闪而过 */}
            {probe ? (
              <div
                className={probe.ok ? "settings-result is-ok" : "settings-result is-error"}
                role="status"
              >
                {probe.ok ? <IconCheck className="i-14" /> : <IconWarning className="i-14" />}
                <span>{describeProbeResult(probe)}</span>
                {/* 自签证书探测失败时 Rust 已读回服务器指纹，这里给一键采纳入口 */}
                {!probe.ok && probe.suggestedFingerprint ? (
                  <button
                    type="button"
                    className="btn btn-soft"
                    onClick={() => {
                      setCertFingerprint(probe.suggestedFingerprint ?? "");
                      setProbe(null);
                      toast("已填入服务器证书指纹，请点击「保存并重连」", "success");
                    }}
                  >
                    使用服务器指纹
                  </button>
                ) : null}
              </div>
            ) : null}

            <div className="settings-actions">
              <button type="submit" className="btn btn-primary" disabled={saving || testing}>
                {saving ? "保存中…" : "保存并重连"}
              </button>
              <span className="settings-dirty">
                {saving
                  ? "正在写入连接配置…"
                  : baseUrl.trim() !== connection.baseUrl ||
                      apiKey.trim() !== connection.apiKey ||
                      certFingerprint.trim() !== connection.certFingerprint
                    ? "有未保存的修改"
                    : "与当前生效配置一致"}
              </span>
            </div>
          </form>

          {/* 右栏：当前生效状态 */}
          <aside className="settings-card">
            <div className="settings-card-head">
              <h3>当前生效</h3>
              <p>这里显示的是 Rust 侧正在使用、也是每次请求实际发出的配置。</p>
            </div>

            <dl className="settings-facts">
              <div>
                <dt>连接地址</dt>
                <dd className="mono">{connection.baseUrl}</dd>
              </div>
              <div>
                <dt>认证方式</dt>
                <dd>API Key（x-api-key 头）</dd>
              </div>
              <div>
                <dt>TLS 校验</dt>
                <dd>{connection.certFingerprint ? "固定证书指纹" : "系统 CA"}</dd>
              </div>
              <div>
                <dt>连接状态</dt>
                <dd>
                  <span
                    className={
                      online
                        ? "settings-status is-online"
                        : pending
                          ? "settings-status is-pending"
                          : "settings-status is-offline"
                    }
                  >
                    <IconShield className="i-12" />
                    {statusText}
                  </span>
                </dd>
              </div>
              <div>
                <dt>往返延迟</dt>
                <dd className="mono">{status.latencyMs === null ? "--" : `${status.latencyMs} ms`}</dd>
              </div>
              <div>
                <dt>运行时长</dt>
                <dd className="mono">{online ? formatUptime(status.uptimeSecs) : "--:--:--"}</dd>
              </div>
            </dl>

            {/* 最近的探测失败原因直接显示，方便排查地址/证书/密钥问题 */}
            {status.error ? (
              <p className="settings-error" title={status.error}>
                {status.error}
              </p>
            ) : null}

            <p className="form-note">
              配置保存在本机：localStorage 中保存一份供下次启动读取，同时写入 Tauri
              进程内存供 REST 代理使用。API Key 以明文存放，仅当前系统用户可读。
            </p>
          </aside>
        </div>
      </div>

      <footer className="panel-foot">
        <span>保存后立即生效，无需重启 master。</span>
        <span className="foot-meta">
          <span>
            {connection.certFingerprint ? "TLS：固定证书指纹" : "TLS：系统 CA 校验"}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>轮询周期 8 秒</span>
        </span>
      </footer>
    </section>
  );
}