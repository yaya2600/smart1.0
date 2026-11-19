// 中继弹窗：SOCKS5 本地监听 + 反向端口转发（rportfwd）。
//
// 两条链路的差异与 Rust `commands/sockets.rs` 保持一致：
// - SOCKS5 监听器由 master 进程自己绑定（默认 127.0.0.1），新增 / 关闭即时生效；
// - rportfwd 真正在 agent 侧执行，下发后等 agent 回包，列表读服务端账本。
//
// 所有数据都走 Tauri command，界面里不出现 fetch / XHR / WebSocket。
// 状态与命令调用在 useRelayController，表单与列表在 SocksRelayPanel /
// RportfwdPanel，本文件只负责弹出层布局。
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { defaultSocketRelayGateway, type SocketRelayGateway } from "../lib/socketsApi";
import { IconRadar } from "./icons";
import { RportfwdPanel } from "./RportfwdPanel";
import { SocksRelayPanel } from "./SocksRelayPanel";
import { useRelayController } from "./useRelayController";

/** 中继弹窗入参。 */
export interface SocketRelayDialogProps {
  /** 目标 agent 的 8 位短 id */
  agentId: string;
  /** 主机名，用于标题副文案 */
  host: string;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 数据网关；单测与联调时可注入假实现，默认走 Tauri command */
  gateway?: SocketRelayGateway;
}

/** 中继弹窗。挂载即并卡拉两张列表，成功后刷新当前表。 */
export function SocketRelayDialog({
  agentId,
  host,
  onClose,
  gateway = defaultSocketRelayGateway,
}: SocketRelayDialogProps) {
  // 弹窗的全部状态与动作
  const relay = useRelayController(agentId, gateway);

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent className="max-w-[720px]" aria-busy={relay.busy}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-surface-2 text-primary"
              aria-hidden="true"
            >
              <IconRadar className="i-16" />
            </span>
            <div>
              <DialogTitle>中继 / 端口转发</DialogTitle>
              <DialogDescription>
                <span className="mono">{agentId}</span> · {host} · SOCKS5 由本机监听，反向转发在 agent 侧执行
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <form
          onSubmit={(event) => {
            event.preventDefault();
            void relay.handleSubmit();
          }}
        >
          <div className="listener-form">
            <div className="segmented relay-tabs">
              <button
                type="button"
                role="tab"
                aria-selected={relay.tab === "socks"}
                className={relay.tab === "socks" ? "seg is-active" : "seg"}
                onClick={() => relay.switchTab("socks")}
              >
                SOCKS5 中继
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={relay.tab === "rport"}
                className={relay.tab === "rport" ? "seg is-active" : "seg"}
                onClick={() => relay.switchTab("rport")}
              >
                反向端口转发
              </button>
            </div>

            {relay.tab === "socks" ? (
              <SocksRelayPanel
                bindAddr={relay.socksBindAddr}
                onBindAddrChange={relay.setSocksBindAddr}
                bindAddrError={relay.errors.socksBindAddr}
                port={relay.socksPort}
                onPortChange={relay.setSocksPort}
                portError={relay.errors.socksPort}
                rows={relay.socksRows}
                loading={relay.loading}
                listError={relay.listError}
                busyKey={relay.busyKey}
                clearing={relay.clearing}
                clearDisabled={relay.clearDisabled}
                onKill={(row) => void relay.handleKillSocks(row)}
                onClear={() => void relay.handleClear()}
                onRefresh={relay.refresh}
              />
            ) : (
              <RportfwdPanel
                values={relay.rport}
                onChange={relay.changeRport}
                errors={relay.errors}
                rows={relay.rportRows}
                loading={relay.loading}
                listError={relay.listError}
                busyKey={relay.busyKey}
                clearing={relay.clearing}
                clearDisabled={relay.clearDisabled}
                onRemove={(row) => void relay.handleRemoveRport(row)}
                onClear={() => void relay.handleClear()}
                onRefresh={relay.refresh}
              />
            )}

            {relay.formError ? (
              <p className="field-error is-visible relay-error" role="alert">
                {relay.formError}
              </p>
            ) : null}
          </div>

          <DialogFooter>
            <Button variant="soft" type="button" onClick={onClose}>
              关闭
            </Button>
            <Button variant="primary" type="submit" disabled={relay.busy || relay.loading}>
              {relay.busy ? "提交中…" : relay.tab === "socks" ? "启动监听" : "下发转发"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
