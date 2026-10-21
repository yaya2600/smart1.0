// 新建监听器弹窗：字段与校验对齐 teamserver 的 ListenerConfig。
//
// 视觉沿用 pic/index.html 的 #listenerModal（476px 卡片、五段式表单、底部操作条）。
// 与原型的差异：原型只有 HTTPS/TCP/DNS/SMB 四个演示按钮，这里按真实协议提供
// HTTPS / HTTP / DNS / SMB / External 五个档位，HTTPS 与 HTTP 都提交 http 协议。
import { useEffect, useState, type FormEvent } from "react";
import { IconClose, IconRadar } from "./icons";
import type { ListenerCreateInput, ListenerProtocolChoice } from "../lib/listenerActions";

/** 表单字段键；用于错误定位与输入时清除错误。 */
type FieldKey = "name" | "host" | "port" | "pipe" | "domain" | "endpoint";

/** 字段错误集合；没有错误的字段不出现。 */
type FieldErrors = Partial<Record<FieldKey, string>>;

/** 端口合法范围，单位：端口号。 */
const MIN_PORT = 1;
const MAX_PORT = 65535;

/** 协议按钮顺序与文案。 */
const PROTOCOL_OPTIONS: { value: ListenerProtocolChoice; label: string }[] = [
  { value: "https", label: "HTTPS" },
  { value: "http", label: "HTTP" },
  { value: "dns", label: "DNS" },
  { value: "smb", label: "SMB" },
  { value: "external", label: "External" },
];

/** 切换协议时使用的默认端口；SMB / External 不需要端口，留空。 */
const DEFAULT_PORTS: Record<ListenerProtocolChoice, string> = {
  https: "443",
  http: "8080",
  dns: "53",
  smb: "",
  external: "",
};

/** 通用文本字段：统一 label、错误提示、等宽字体与无障碍属性。 */
function TextField({
  id,
  label,
  value,
  onChange,
  error,
  required = false,
  placeholder,
  mono = false,
  inputMode,
  hint,
  autoFocus = false,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (next: string) => void;
  error?: string;
  required?: boolean;
  placeholder?: string;
  mono?: boolean;
  inputMode?: "numeric";
  hint?: string;
  autoFocus?: boolean;
}) {
  const errorId = `${id}Error`;
  return (
    <div className="field">
      <label htmlFor={id}>
        {label}
        {required ? <span className="req">必填</span> : null}
      </label>
      <input
        id={id}
        className={[mono ? "mono" : "", error ? "is-invalid" : ""].filter(Boolean).join(" ")}
        value={value}
        placeholder={placeholder}
        autoComplete="off"
        spellCheck={false}
        autoFocus={autoFocus}
        inputMode={inputMode}
        aria-describedby={error ? errorId : undefined}
        aria-invalid={error ? "true" : undefined}
        onChange={(event) => onChange(event.target.value)}
      />
      {hint && !error ? <p className="form-hint">{hint}</p> : null}
      <p className={error ? "field-error is-visible" : "field-error"} id={errorId}>
        {error ?? ""}
      </p>
    </div>
  );
}

/** 组件入参。 */
export interface ListenerDialogProps {
  /** 父级创建请求是否进行中；true 时禁用提交与关闭 */
  submitting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交合法表单 */
  onSubmit: (input: ListenerCreateInput) => void;
}

/** 新建监听器弹窗。父级只在打开时挂载，关闭即销毁并重置表单。 */
export function ListenerDialog({ submitting, onClose, onSubmit }: ListenerDialogProps) {
  // 名称
  const [name, setName] = useState("");
  // 当前协议档位
  const [protocol, setProtocol] = useState<ListenerProtocolChoice>("https");
  // HTTP/DNS 绑定地址
  const [hostBind, setHostBind] = useState("0.0.0.0");
  // HTTP/DNS 绑定端口
  const [portBind, setPortBind] = useState(DEFAULT_PORTS.https);
  // HTTP 回连主机
  const [callbackHost, setCallbackHost] = useState("127.0.0.1");
  // SMB 管道名
  const [pipeName, setPipeName] = useState("smartlink_pipe");
  // DNS 域名
  const [domain, setDomain] = useState("");
  // External 端点
  const [endpoint, setEndpoint] = useState("/bridge");
  // 字段错误
  const [errors, setErrors] = useState<FieldErrors>({});

  const isHttp = protocol === "https" || protocol === "http";

  // Esc 关闭；提交中不允许关闭，避免请求结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, submitting]);

  /** 输入变化时清除该字段的旧错误。 */
  const clearError = (key: FieldKey) => {
    setErrors((previous) => {
      if (!previous[key]) return previous;
      const next = { ...previous };
      delete next[key];
      return next;
    });
  };

  /** 切换协议：若端口仍是上一协议的默认值，则自动替换为新协议默认值。 */
  const selectProtocol = (next: ListenerProtocolChoice) => {
    const previousDefault = DEFAULT_PORTS[protocol];
    if (!portBind.trim() || portBind.trim() === previousDefault) {
      setPortBind(DEFAULT_PORTS[next]);
    }
    setProtocol(next);
    setErrors({});
  };

  /** 按协议校验必填项；返回 true 表示可以提交。 */
  const validate = (): boolean => {
    const next: FieldErrors = {};
    if (!name.trim()) next.name = "请输入监听器名称";

    if (isHttp || protocol === "dns") {
      if (!hostBind.trim()) next.host = "请输入监听地址";
      const portText = portBind.trim();
      const portNumber = Number(portText);
      if (!/^\d+$/.test(portText) || portNumber < MIN_PORT || portNumber > MAX_PORT) {
        next.port = "端口需为 1–65535 之间的整数";
      }
    }

    if (protocol === "dns" && !domain.trim()) next.domain = "请输入 DNS C2 域名";
    if (protocol === "smb" && !pipeName.trim()) next.pipe = "请输入命名管道名";
    if (protocol === "external") {
      const value = endpoint.trim();
      if (!value) {
        next.endpoint = "请输入外部端点路径";
      } else if (!value.startsWith("/")) {
        next.endpoint = "端点必须以 / 开头，例如 /bridge";
      }
    }

    setErrors(next);
    return Object.keys(next).length === 0;
  };

  /** 表单提交：先校验，再交给父级发真实 REST 请求。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (submitting || !validate()) return;
    onSubmit({
      name: name.trim(),
      protocol,
      hostBind: hostBind.trim(),
      portBind: portBind.trim(),
      callbackHost: callbackHost.trim(),
      pipeName: pipeName.trim(),
      domain: domain.trim(),
      endpoint: endpoint.trim(),
    });
  };

  /** 按当前协议生成底部说明。 */
  const note =
    protocol === "external"
      ? "External 监听器会在 teamserver 主 HTTP 端口注册一个路径，启动后接收外部 C2 中转流量。"
      : protocol === "smb"
        ? "SMB 监听器通过命名管道接收中转流量，不占用新的 TCP 端口。"
        : protocol === "dns"
          ? "DNS 监听器使用 UDP 端口接收查询；创建后需手动启动才会开始解析。"
          : "HTTP/HTTPS 监听器启动后才会绑定端口；HTTPS 未提供证书时由 teamserver 生成自签名证书。";

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !submitting) onClose();
      }}
    >
      <div className="dialog" role="dialog" aria-modal="true" aria-labelledby="listenerDialogTitle">
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon accent" aria-hidden="true">
              <IconRadar className="i-16" />
            </span>
            <div>
              <h2 id="listenerDialogTitle">新建监听器</h2>
              <p>创建后处于未启动状态，需在列表中手动启动。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭新建监听器"
            onClick={onClose}
            disabled={submitting}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <form className="listener-form" onSubmit={handleSubmit} noValidate>
          <TextField
            id="listenerName"
            label="名称"
            required
            autoFocus
            value={name}
            placeholder="例如：https-lab-03"
            error={errors.name}
            onChange={(next) => {
              setName(next);
              clearError("name");
            }}
          />

          <div className="field">
            <span className="field-label">协议</span>
            <div className="proto-group listener-proto-group" role="group" aria-label="监听器协议">
              {PROTOCOL_OPTIONS.map((option) => {
                const active = option.value === protocol;
                return (
                  <button
                    key={option.value}
                    type="button"
                    className={active ? "proto-btn is-active" : "proto-btn"}
                    aria-pressed={active}
                    onClick={() => selectProtocol(option.value)}
                  >
                    {option.label}
                  </button>
                );
              })}
            </div>
          </div>

          {isHttp || protocol === "dns" ? (
            <div className="field-row">
              <TextField
                id="listenerHost"
                label="监听地址"
                required
                mono
                value={hostBind}
                error={errors.host}
                onChange={(next) => {
                  setHostBind(next);
                  clearError("host");
                }}
              />
              <TextField
                id="listenerPort"
                label="端口"
                required
                mono
                inputMode="numeric"
                value={portBind}
                error={errors.port}
                onChange={(next) => {
                  setPortBind(next);
                  clearError("port");
                }}
              />
            </div>
          ) : null}

          {isHttp ? (
            <TextField
              id="listenerCallbackHost"
              label="回连主机"
              mono
              value={callbackHost}
              placeholder="127.0.0.1"
              hint="多个主机用逗号分隔；留空时回落到 127.0.0.1。"
              onChange={setCallbackHost}
            />
          ) : null}

          {protocol === "dns" ? (
            <TextField
              id="listenerDomain"
              label="C2 域名"
              required
              mono
              value={domain}
              placeholder="例如：c2.example.com"
              error={errors.domain}
              onChange={(next) => {
                setDomain(next);
                clearError("domain");
              }}
            />
          ) : null}

          {protocol === "smb" ? (
            <TextField
              id="listenerPipe"
              label="命名管道"
              required
              mono
              value={pipeName}
              placeholder="例如：smartlink_pipe"
              error={errors.pipe}
              onChange={(next) => {
                setPipeName(next);
                clearError("pipe");
              }}
            />
          ) : null}

          {protocol === "external" ? (
            <TextField
              id="listenerEndpoint"
              label="外部端点"
              required
              mono
              value={endpoint}
              placeholder="/bridge"
              error={errors.endpoint}
              onChange={(next) => {
                setEndpoint(next);
                clearError("endpoint");
              }}
            />
          ) : null}

          <p className="form-note">{note}</p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "创建中…" : "创建监听器"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}