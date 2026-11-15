// 监听器配置弹窗：新建（mode="create"）与编辑（mode="edit"）共用同一套表单。
//
// 当前产品只保留 HTTP 一种监听器传输；HTTPS 与 HTTP 都提交 Core 的 http 配置，
// 由 secure 字段决定是否启用 TLS。
//
// HTTPS 可选填 PEM 证书 / 私钥文件路径（P19）：两项都填才透传给 Core，
// 都留空时由 Core 生成运行时自签证书（该证书指纹每次启动都会变化）。
//
// 编辑模式（P18b-2）由父级传入 initial 回填当前配置；名称只读，因为
// listener_update 要求内层 config.name 与目标名一致，不允许隐式改名。
import { useEffect, useState, type FormEvent } from "react";
import { IconClose, IconRadar } from "../icons";
import type { ListenerCreateInput, ListenerProtocolChoice } from "../../lib/listenerActions";
import { TextField } from "./TextField";

/** 表单字段键；用于错误定位与输入时清除错误。 */
type FieldKey = "name" | "host" | "port" | "cert" | "key";

/** 字段错误集合；没有错误的字段不出现。 */
type FieldErrors = Partial<Record<FieldKey, string>>;

/** 端口合法范围，单位：端口号。 */
const MIN_PORT = 1;
const MAX_PORT = 65535;

/** 协议按钮顺序与文案。 */
const PROTOCOL_OPTIONS: { value: ListenerProtocolChoice; label: string }[] = [
  { value: "https", label: "HTTPS" },
  { value: "http", label: "HTTP" },
];

/** 切换协议时使用的默认端口。 */
const DEFAULT_PORTS: Record<ListenerProtocolChoice, string> = {
  https: "443",
  http: "8080",
};

/** 默认监听地址：所有网卡。 */
const DEFAULT_HOST_BIND = "0.0.0.0";

/** 默认回连主机：本机回环，适合单机验证环境。 */
const DEFAULT_CALLBACK_HOST = "127.0.0.1";

/** 弹窗模式：create=新建，edit=编辑已有监听器（P18b-2）。 */
export type ListenerDialogMode = "create" | "edit";

/** 弹窗入参。 */
export interface ListenerDialogProps {
  /** 弹窗模式；缺省为 create */
  mode?: ListenerDialogMode;
  /** 编辑模式的初始值；create 模式忽略 */
  initial?: ListenerCreateInput;
  /** 父级创建 / 保存请求是否进行中；true 时禁用提交与关闭 */
  submitting: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 提交合法表单 */
  onSubmit: (input: ListenerCreateInput) => void;
}

/** 监听器配置弹窗。父级只在打开时挂载（编辑模式按目标名挂 key），关闭即销毁并重置表单。 */
export function ListenerDialog({
  mode = "create",
  initial,
  submitting,
  onClose,
  onSubmit,
}: ListenerDialogProps) {
  // 编辑模式：名称只读，标题与按钮文案切换
  const isEdit = mode === "edit";
  // 名称
  const [name, setName] = useState(initial?.name ?? "");
  // 当前协议档位；默认 HTTPS，与旧界面一致
  const [protocol, setProtocol] = useState<ListenerProtocolChoice>(initial?.protocol ?? "https");
  // 本地绑定地址
  const [hostBind, setHostBind] = useState(initial?.hostBind ?? DEFAULT_HOST_BIND);
  // 本地绑定端口
  const [portBind, setPortBind] = useState(initial?.portBind ?? DEFAULT_PORTS.https);
  // 回连主机
  const [callbackHost, setCallbackHost] = useState(initial?.callbackHost ?? DEFAULT_CALLBACK_HOST);
  // HTTPS 证书 PEM 文件路径；空串表示使用运行时自签证书
  const [certPath, setCertPath] = useState(initial?.certPath ?? "");
  // HTTPS 私钥 PEM 文件路径；必须与证书路径同时填写或同时留空
  const [keyPath, setKeyPath] = useState(initial?.keyPath ?? "");
  // 字段错误
  const [errors, setErrors] = useState<FieldErrors>({});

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

  /** 校验必填项；返回 true 表示可以提交。 */
  const validate = (): boolean => {
    const next: FieldErrors = {};
    if (!name.trim()) next.name = "请输入监听器名称";
    if (!hostBind.trim()) next.host = "请输入监听地址";
    const portText = portBind.trim();
    const portNumber = Number(portText);
    if (!/^\d+$/.test(portText) || portNumber < MIN_PORT || portNumber > MAX_PORT) {
      next.port = "端口需为 1–65535 之间的整数";
    }
    // 证书与私钥由 rustls 成对加载，只填一半必然启动失败，这里提前拦住。
    if (protocol === "https") {
      const certFilled = certPath.trim() !== "";
      const keyFilled = keyPath.trim() !== "";
      if (certFilled !== keyFilled) {
        const message = "证书与私钥路径需同时填写，或同时留空使用自签证书";
        next.cert = message;
        next.key = message;
      }
    }
    setErrors(next);
    return Object.keys(next).length === 0;
  };

  /** 表单提交：先校验，再交给父级发 Tauri command。 */
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (submitting || !validate()) return;
    onSubmit({
      name: name.trim(),
      protocol,
      hostBind: hostBind.trim(),
      portBind: portBind.trim(),
      callbackHost: callbackHost.trim(),
      certPath: certPath.trim(),
      keyPath: keyPath.trim(),
    });
  };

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
              <h2 id="listenerDialogTitle">{isEdit ? "编辑监听器" : "新建监听器"}</h2>
              <p>
                {isEdit
                  ? "保存后由 Core 整体替换配置；运行中的监听器会先停止再按新配置重启。"
                  : "创建后处于未启动状态，需在列表中手动启动。"}
              </p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label={isEdit ? "关闭编辑监听器" : "关闭新建监听器"}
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
            autoFocus={!isEdit}
            readOnly={isEdit}
            value={name}
            placeholder="例如：https-lab-03"
            hint={isEdit ? "编辑时不能改名；需要换名请新建监听器再删除旧的。" : undefined}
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

          {protocol === "https" ? (
            <div className="field-row">
              <TextField
                id="listenerCertPath"
                label="证书路径"
                mono
                value={certPath}
                placeholder="C:\\certs\\listener.crt"
                hint="PEM 文件路径；两项都留空时由 Core 生成运行时自签证书（指纹每次启动会变化）。"
                error={errors.cert}
                onChange={(next) => {
                  setCertPath(next);
                  clearError("cert");
                }}
              />
              <TextField
                id="listenerKeyPath"
                label="私钥路径"
                mono
                value={keyPath}
                placeholder="C:\\certs\\listener.key"
                error={errors.key}
                onChange={(next) => {
                  setKeyPath(next);
                  clearError("key");
                }}
              />
            </div>
          ) : null}

          <TextField
            id="listenerCallbackHost"
            label="回连主机"
            mono
            value={callbackHost}
            placeholder="127.0.0.1"
            hint="多个主机用逗号分隔；留空时回落到 127.0.0.1。"
            onChange={setCallbackHost}
          />

          <p className="form-note">
            HTTP/HTTPS 监听器启动后才会绑定端口；HTTPS 指定证书后 Core 每 30 秒检查文件变更并热加载，未提供时生成运行时自签名证书。
          </p>

          <div className="dialog-foot">
            <button type="button" className="btn btn-ghost" onClick={onClose} disabled={submitting}>
              取消
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting
                ? isEdit
                  ? "保存中…"
                  : "创建中…"
                : isEdit
                  ? "保存配置"
                  : "创建监听器"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
