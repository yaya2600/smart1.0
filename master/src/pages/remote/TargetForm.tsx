// 远程目标新建 / 编辑弹窗：只管理表单本地状态，保存动作交回页面统一处理。
// 密码只存在组件内存里，提交后立刻随组件卸载丢失；不得写入 URL、日志或 Toast。

import { useId, useState, type FormEvent } from "react";
import { Button } from "../../components/ui/button";
import { Checkbox } from "../../components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import { Input } from "../../components/ui/input";
import type { RemoteProtocol, RemoteTarget, RemoteTargetDraft } from "../../lib/remoteApi";

/** 协议默认端口：切换协议时只有端口还停在旧默认值才跟着换。 */
export const DEFAULT_PORT: Record<RemoteProtocol, number> = {
  ssh: 22,
  rdp: 3389,
};

/** 表单提交内容；secret 为 null 表示本次不修改凭据。 */
export interface TargetFormSubmit {
  draft: RemoteTargetDraft;
  secret: string | null;
}

export interface TargetFormProps {
  /** null 表示新建；传目标表示编辑。 */
  target: RemoteTarget | null;
  /** 新建时的默认协议：从 SSH / RDP 页签点「新建连接」时带进来；编辑时以目标自身协议为准。 */
  defaultProtocol?: RemoteProtocol;
  /** 关闭弹窗。 */
  onClose: () => void;
  /** 保存：新建走 create，编辑走 update，secret 非空时再 saveCredential。 */
  onSubmit: (submit: TargetFormSubmit) => Promise<void>;
}

/** 远程目标表单弹窗。 */
export function TargetForm({ target, defaultProtocol, onClose, onSubmit }: TargetFormProps) {
  const editing = target !== null;
  const idPrefix = useId();
  const [title, setTitle] = useState(target?.title ?? "");
  const [protocol, setProtocol] = useState<RemoteProtocol>(target?.protocol ?? defaultProtocol ?? "ssh");
  const [host, setHost] = useState(target?.host ?? "");
  const [portText, setPortText] = useState(
    String(target?.port ?? DEFAULT_PORT[target?.protocol ?? defaultProtocol ?? "ssh"]),
  );
  const [username, setUsername] = useState(target?.username ?? "");
  // 编辑态恒为空：不把旧密码回显到界面
  const [password, setPassword] = useState("");
  // 编辑态必须显式勾选「更新密码」才启用密码框
  const [changePassword, setChangePassword] = useState(!editing);
  const [formError, setFormError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);

  /** 切协议：端口若还是旧协议默认值就跟着换，用户手改过的端口保留。 */
  const handleProtocolChange = (next: RemoteProtocol) => {
    if (next === protocol) return;
    setPortText((current) => {
      const oldDefault = String(DEFAULT_PORT[protocol]);
      return current.trim() === oldDefault ? String(DEFAULT_PORT[next]) : current;
    });
    setProtocol(next);
    setFormError(null);
  };

  /** 提交前做最小校验：主机必填、端口 1-65535、勾选更新密码时新密码必填。 */
  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (submitting) return;
    const nextHost = host.trim();
    const nextPort = Number(portText);
    if (nextHost === "") {
      setFormError("请填写主机地址");
      return;
    }
    if (!Number.isInteger(nextPort) || nextPort < 1 || nextPort > 65535) {
      setFormError("端口必须是 1 到 65535 之间的整数");
      return;
    }
    if (editing && changePassword && password === "") {
      setFormError("勾选「更新密码」后请输入新密码");
      return;
    }
    const secret = password !== "" && (!editing || changePassword) ? password : null;
    const draft: RemoteTargetDraft = {
      protocol,
      host: nextHost,
      port: nextPort,
      username: username.trim(),
      title: title.trim(),
    };
    setSubmitting(true);
    setFormError(null);
    try {
      await onSubmit({ draft, secret });
      setSubmitting(false);
      onClose();
    } catch {
      // 具体错误已由页面弹成 error Toast，这里只留一句「弹窗还开着」的提示
      setFormError("保存失败，请查看右下角提示");
      setSubmitting(false);
    }
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !submitting) onClose();
      }}
    >
      <DialogContent className="remote-form-dialog" showCloseButton={!submitting} aria-busy={submitting}>
        <DialogHeader>
          <DialogTitle>{editing ? "编辑远程目标" : "新建远程连接"}</DialogTitle>
          <DialogDescription>
            {editing ? "修改地址或备注；密码留空则保持原凭据。" : "保存后可在左侧列表选择并查看详情。"}
          </DialogDescription>
        </DialogHeader>

        <form className="remote-form" onSubmit={(event) => void handleSubmit(event)}>
          <div className="remote-field">
            <label htmlFor={`${idPrefix}-title`}>备注</label>
            <Input
              id={`${idPrefix}-title`}
              value={title}
              placeholder="可空，例如：生产跳板机"
              autoComplete="off"
              onChange={(event) => setTitle(event.target.value)}
            />
          </div>

          <div className="remote-field">
            <span className="remote-field-label">协议</span>
            <div className="remote-seg" role="group" aria-label="选择协议">
              {(["ssh", "rdp"] as const).map((key) => (
                <Button
                  key={key}
                  type="button"
                  size="sm"
                  variant={protocol === key ? "soft" : "ghost"}
                  className={protocol === key ? "remote-seg-btn is-active" : "remote-seg-btn"}
                  aria-pressed={protocol === key}
                  onClick={() => handleProtocolChange(key)}
                >
                  {key === "ssh" ? "SSH" : "RDP"}
                </Button>
              ))}
            </div>
          </div>

          <div className="remote-field-row">
            <div className="remote-field">
              <label htmlFor={`${idPrefix}-host`}>主机</label>
              <Input
                id={`${idPrefix}-host`}
                value={host}
                placeholder="IP 或域名"
                autoComplete="off"
                autoFocus
                aria-invalid={formError !== null && host.trim() === ""}
                onChange={(event) => setHost(event.target.value)}
              />
            </div>
            <div className="remote-field">
              <label htmlFor={`${idPrefix}-port`}>端口</label>
              <Input
                id={`${idPrefix}-port`}
                value={portText}
                inputMode="numeric"
                autoComplete="off"
                onChange={(event) => setPortText(event.target.value)}
              />
            </div>
          </div>

          <div className="remote-field">
            <label htmlFor={`${idPrefix}-username`}>用户名</label>
            <Input
              id={`${idPrefix}-username`}
              value={username}
              placeholder="登录用户名"
              autoComplete="off"
              onChange={(event) => setUsername(event.target.value)}
            />
          </div>

          <div className="remote-field">
            <div className="remote-password-head">
              <label htmlFor={`${idPrefix}-password`}>密码</label>
              {editing ? (
                <span className="remote-password-toggle">
                  <Checkbox
                    id={`${idPrefix}-change-password`}
                    checked={changePassword}
                    onCheckedChange={(next) => {
                      const checked = next === true;
                      setChangePassword(checked);
                      // 取消勾选时清空内存里的新密码，避免误提交
                      if (!checked) setPassword("");
                    }}
                  />
                  <label htmlFor={`${idPrefix}-change-password`}>更新密码</label>
                </span>
              ) : null}
            </div>
            <Input
              id={`${idPrefix}-password`}
              type="password"
              value={password}
              placeholder={editing ? "留空则不修改" : "可选，保存为凭据"}
              autoComplete="new-password"
              disabled={editing && !changePassword}
              onChange={(event) => setPassword(event.target.value)}
            />
          </div>

          {formError !== null ? (
            <p className="remote-form-error" role="alert">
              {formError}
            </p>
          ) : null}

          <DialogFooter>
            <Button type="button" variant="ghost" disabled={submitting} onClick={onClose}>
              取消
            </Button>
            <Button type="submit" variant="primary" disabled={submitting}>
              {submitting ? "保存中…" : editing ? "保存修改" : "创建连接"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
