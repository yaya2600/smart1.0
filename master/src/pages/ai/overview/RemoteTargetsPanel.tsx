// 会话总览里的 SSH / RDP 页签内容：远程目标列表 + 新建 / 编辑 / 删除 / 连接。
// 数据与写操作全部复用远程页的 useRemoteTargets，本组件只做列表编排，
// 不直接调 invoke，也不出现 fetch / XHR / WebSocket。
// 连接成功后把「页签 + 选中目标 + 新会话」写进 remoteView，再跳到独立远程页，
// 由那边的会话视图接管画面与键鼠，避免在总览里重复实现一套终端。
import { useEffect, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { Play, Plus } from "lucide-react";
import { Button } from "../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { useToast } from "../../../components/ui/toast";
import { remoteApi, type RemoteProtocol, type RemoteTarget } from "../../../lib/remoteApi";
import { EmptyState } from "../../remote/EmptyState";
import { Pane } from "../../remote/Pane";
import { TargetForm, type TargetFormSubmit } from "../../remote/TargetForm";
import { TargetList, targetDisplayTitle } from "../../remote/TargetList";
import { remoteErrorText, type RemoteTargetsApi } from "../../remote/useRemoteTargets";
import { writeRemoteView } from "../../remote/remoteView";
// 远程页样式与总览共用：目标卡片、空态、删除弹窗都在这里定义
import "../../remote/remote.css";

/** 后端 RDP 错误码统一前缀（如 RDP_CONNECT_FAILED）；命中时按「告警」而不是「故障」上色。 */
const RDP_ERROR_PREFIX = "RDP_";

/** 弹窗状态：新建与编辑互斥，关闭时为 null。 */
type FormState = { mode: "create" } | { mode: "edit"; target: RemoteTarget };

/** 协议徽章 / 标题文案。 */
function protocolLabel(protocol: RemoteProtocol): string {
  return protocol === "ssh" ? "SSH" : "RDP";
}

export interface RemoteTargetsPanelProps {
  /** 远程目标数据与写操作（由页面持有，切换页签不重复读库） */
  api: RemoteTargetsApi;
  /** 当前页签对应的协议；只展示该协议的目标 */
  protocol: RemoteProtocol;
  /** 顶部「新建连接 / +SSH / +RDP」的建单请求：非空即打开新建表单 */
  createRequest: RemoteProtocol | null;
  /** 建单请求已消费：清掉父组件的请求值，避免重新挂载时再弹一次 */
  onCreateConsumed: () => void;
}

/** SSH / RDP 页签面板。 */
export function RemoteTargetsPanel({
  api,
  protocol,
  createRequest,
  onCreateConsumed,
}: RemoteTargetsPanelProps) {
  const navigate = useNavigate();
  const toast = useToast();
  /** 当前选中的目标 id；只影响「连接」按钮是否可用 */
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [form, setForm] = useState<FormState | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<RemoteTarget | null>(null);
  const [deleting, setDeleting] = useState(false);
  /** 正在发起连接的目标 id；非空时按钮禁用，避免连点建出多个重复会话 */
  const [connectingId, setConnectingId] = useState<number | null>(null);
  /** 连接锁：setState 是异步的，仅靠 disabled 拦不住第二次点击，用同步 ref 做真锁 */
  const connectingRef = useRef(false);

  // 顶部的建单请求由父组件持有：非空就开表单，然后立刻回调清空。
  // 消费式请求可以覆盖「从会话页签点 +SSH → 面板刚挂载」这种情况，
  // 换成递增信号会被挂载那一刻的初始值吃掉。
  useEffect(() => {
    if (createRequest === null) return;
    setForm({ mode: "create" });
    onCreateConsumed();
  }, [createRequest, onCreateConsumed]);

  const targets = api.targets.filter((target) => target.protocol === protocol);
  const selected = targets.find((target) => target.id === selectedId) ?? null;

  /** 真发连接：成功后写入现场并跳到远程页的会话视图；失败按错误前缀分色。 */
  const handleConnect = async (target: RemoteTarget) => {
    if (connectingRef.current) return;
    connectingRef.current = true;
    setConnectingId(target.id);
    try {
      const sessionId = await remoteApi.open(target.id);
      // 远程页挂载时读这份现场，直接落在终端而不是目标详情
      writeRemoteView({ tab: protocol, selectedId: target.id, sessionId });
      navigate("/remote");
      toast("已发起连接", "success");
    } catch (cause) {
      // 后端错误原文直接交给用户；RDP_* 多为远端协商问题，用黄色告警区分
      const message = remoteErrorText(cause);
      toast(message, message.includes(RDP_ERROR_PREFIX) ? "warn" : "error");
    } finally {
      connectingRef.current = false;
      setConnectingId(null);
    }
  };

  /** 新建 + 编辑共用的保存入口；错误在这里统一弹 Toast，并继续抛给表单保留弹窗。 */
  const handleSubmit = async ({ draft, secret }: TargetFormSubmit) => {
    if (form === null) return;
    const editingId = form.mode === "edit" ? form.target.id : null;
    try {
      const id = editingId ?? (await api.createTarget(draft, secret ?? undefined));
      if (editingId !== null) await api.updateTarget(id, draft);
      setSelectedId(id);
      if (editingId === null) {
        toast("已新建远程连接", "success");
      } else if (secret === null) {
        toast("已保存修改", "success");
      } else {
        // 资料已落库：凭据失败只提示一次，不回滚资料，也允许关闭表单
        let credentialOk = true;
        await api.saveCredential(id, secret).catch((cause) => {
          credentialOk = false;
          toast(`资料已保存，但凭据更新失败：${remoteErrorText(cause)}`, "error");
        });
        if (credentialOk) toast("已保存修改并更新凭据", "success");
      }
    } catch (cause) {
      toast(`保存失败：${remoteErrorText(cause)}`, "error");
      throw cause;
    }
  };

  /** 二次确认后删除；成功后清掉选中项。 */
  const handleConfirmDelete = async () => {
    if (deleteTarget === null) return;
    setDeleting(true);
    try {
      const id = deleteTarget.id;
      await api.removeTarget(id);
      if (selectedId === id) setSelectedId(null);
      setDeleteTarget(null);
      toast("已删除远程目标", "success");
    } catch (cause) {
      toast(`删除失败：${remoteErrorText(cause)}`, "error");
    } finally {
      setDeleting(false);
    }
  };

  const openCreate = () => setForm({ mode: "create" });
  const openEdit = (target: RemoteTarget) => setForm({ mode: "edit", target });

  return (
    <div className="overview-remote">
      <Pane
        title={`${protocolLabel(protocol)} 目标`}
        actions={
          <>
            <Button
              type="button"
              size="sm"
              variant="primary"
              disabled={selected === null || connectingId !== null}
              onClick={() => {
                if (selected !== null) void handleConnect(selected);
              }}
            >
              <Play className="size-4" />
              {connectingId !== null && connectingId === selected?.id ? "连接中…" : "连接"}
            </Button>
          </>
        }
      >
        {api.error !== null ? (
          <div className="events-alert" role="alert">
            <span>读取远程目标失败：{api.error}</span>
          </div>
        ) : null}
        {api.loading && api.targets.length === 0 ? (
          <p className="remote-hint">正在读取远程目标…</p>
        ) : targets.length === 0 ? (
          <EmptyState
            title={
              api.targets.length === 0
                ? "还没有保存的远程目标"
                : `当前 ${protocolLabel(protocol)} 页签没有目标`
            }
            description={
              api.targets.length === 0
                ? "新建一个 SSH 或 RDP 目标，地址与凭据会保存在本机。"
                : "切换到另一个协议，或新建一个连接。"
            }
            action={
              <Button type="button" variant="primary" onClick={openCreate}>
                <Plus className="size-4" />
                新建目标
              </Button>
            }
          />
        ) : (
          <TargetList
            targets={targets}
            selectedId={selectedId}
            onSelect={setSelectedId}
            onEdit={openEdit}
            onDelete={setDeleteTarget}
          />
        )}
      </Pane>

      {/* 表单打开时才挂载：key 保证新建与编辑切换时表单状态不会串 */}
      {form !== null ? (
        <TargetForm
          key={form.mode === "edit" ? `edit-${form.target.id}` : "create"}
          target={form.mode === "edit" ? form.target : null}
          defaultProtocol={protocol}
          onClose={() => setForm(null)}
          onSubmit={handleSubmit}
        />
      ) : null}

      {/* 删除二次确认：不使用 window.confirm */}
      {deleteTarget !== null ? (
        <Dialog
          open
          onOpenChange={(next) => {
            if (!next && !deleting) setDeleteTarget(null);
          }}
        >
          <DialogContent className="remote-delete-dialog" showCloseButton={!deleting} aria-busy={deleting}>
            <DialogHeader>
              <DialogTitle>删除远程目标</DialogTitle>
              <DialogDescription>删除后需要重新录入地址与凭据。</DialogDescription>
            </DialogHeader>
            <div className="remote-delete-target">
              <span className="remote-delete-name">{targetDisplayTitle(deleteTarget)}</span>
              <span className="mono">
                {deleteTarget.host}:{deleteTarget.port}
              </span>
            </div>
            <DialogFooter>
              <Button type="button" variant="ghost" disabled={deleting} onClick={() => setDeleteTarget(null)}>
                取消
              </Button>
              <Button
                type="button"
                variant="danger"
                disabled={deleting}
                onClick={() => void handleConfirmDelete()}
              >
                {deleting ? "删除中…" : "确认删除"}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
    </div>
  );
}
