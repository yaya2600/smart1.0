// 远程控制页：顶部协议标签 + 左侧目标列表 + 右侧详情 / 已打开会话。
// 数据只来自 useRemoteTargets 与 remoteApi（内部都是 Tauri 命令），页面不出现 fetch / XHR / WebSocket。

import { useCallback, useEffect, useRef, useState } from "react";
import { Maximize2, Minimize2, Pencil, Play, Plus, Trash2 } from "lucide-react";
import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import { useToast } from "../../components/ui/toast";
import { remoteApi, type RemoteTarget } from "../../lib/remoteApi";
import { EmptyState } from "./EmptyState";
import { Pane } from "./Pane";
import { SessionPane } from "../../components/remote/SessionPane";
import { SplitView } from "./SplitView";
import { TabStrip, type RemoteTabKey } from "./TabStrip";
import { TargetForm, type TargetFormSubmit } from "./TargetForm";
import { formatLastUsedLabel, TargetList, targetDisplayTitle } from "./TargetList";
import { remoteErrorText, useRemoteTargets } from "./useRemoteTargets";
import { readRemoteView, writeRemoteView } from "./remoteView";
import "./remote.css";

/** 弹窗状态：新建与编辑互斥，关闭时为 null。 */
type FormState = { mode: "create" } | { mode: "edit"; target: RemoteTarget };

/** 右侧主视图：目标详情 或 已打开会话。 */
type DetailView = "detail" | "session";

/** 后端 RDP 错误码统一前缀（如 RDP_CONNECT_FAILED）；命中时按「告警」而不是「故障」上色。 */
const RDP_ERROR_PREFIX = "RDP_";

/** 协议徽章文案。 */
function protocolLabel(protocol: RemoteTarget["protocol"]): string {
  return protocol === "ssh" ? "SSH" : "RDP";
}

/** 远程控制页入口。 */
export default function RemotePage() {
  // 先还原一次现场（页签 / 选中目标 / 待打开会话），再交给 useState 接管；
  // 从会话总览 SSH / RDP 页签点「连接」跳进来时，要直接落在终端画面上。
  const [restoredView] = useState(readRemoteView);
  const [activeTab, setActiveTab] = useState<RemoteTabKey>(restoredView?.tab ?? "ssh");
  const [selectedId, setSelectedId] = useState<number | null>(restoredView?.selectedId ?? null);
  const [view, setView] = useState<DetailView>(restoredView?.sessionId != null ? "session" : "detail");
  /** 新建会话后交给会话区的待选 id；由 SessionPane 消费。 */
  const [preferredSessionId, setPreferredSessionId] = useState<number | null>(
    restoredView?.sessionId ?? null,
  );
  /**
   * 会话全屏：从会话总览带 sessionId 深链进来时直接铺满整窗，省掉再点一次「全屏」。
   * 这里只改布局，不销毁任何会话实例；退出全屏后终端缓冲与画面都保持原样。
   */
  const [fullscreen, setFullscreen] = useState(restoredView?.sessionId != null);
  /** 正在发起连接的目标 id；非空时按钮禁用，避免连点建出多个重复会话。 */
  const [connectingId, setConnectingId] = useState<number | null>(null);
  /** 连接锁：setState 是异步的，连点时仅靠 disabled 拦不住第二次点击，用同步 ref 做真锁。 */
  const connectingRef = useRef(false);
  const [form, setForm] = useState<FormState | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<RemoteTarget | null>(null);
  const [deleting, setDeleting] = useState(false);
  const toast = useToast();
  const api = useRemoteTargets();

  /** 会话区消费掉待选 id 后回写；保持引用稳定，避免 SessionPane 的 effect 因父页重渲染反复触发。 */
  const handlePreferredConsumed = useCallback(() => setPreferredSessionId(null), []);

  // 页签 / 选中目标一变就记录；返回本页时由 readRemoteView 还原。
  // 会话 id 不在这里写：它是一次性的跳转意图，由会话区消费后即失效。
  useEffect(() => {
    writeRemoteView({ tab: activeTab, selectedId, sessionId: null });
  }, [activeTab, selectedId]);

  // 进入全屏必定看会话：左栏在全屏下隐藏，停在详情视图只剩一块没有目标的空面板。
  useEffect(() => {
    if (fullscreen) setView("session");
  }, [fullscreen]);

  // 全屏快捷键：Ctrl+Shift+F（与 AI 面板的 Ctrl+Shift+J 同族）。
  // 必须在捕获阶段监听：xterm 的隐藏 textarea 与 RdpCanvas 都会在冒泡阶段吞掉按键并转发远端，
  // 只有先拿到 keydown 才能可靠切换全屏。Esc / F11 不能用——那两个要留给远端桌面。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!event.ctrlKey && !event.metaKey) return;
      if (!event.shiftKey) return;
      if (event.key.toLowerCase() !== "f") return;
      const target = event.target as HTMLElement | null;
      if (target !== null) {
        const tag = target.tagName.toLowerCase();
        const editable = tag === "input" || tag === "textarea" || target.isContentEditable;
        // 表单输入框里的同组合键放行；终端键盘区是 xterm 的隐藏 textarea，必须能退出全屏。
        if (editable && target.closest(".xterm") === null) return;
      }
      event.preventDefault();
      event.stopPropagation();
      setFullscreen((current) => !current);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const visibleTargets = api.targets.filter((target) => target.protocol === activeTab);
  const selected = api.targets.find((target) => target.id === selectedId) ?? null;

  // 远程页 → AI 上下文：左侧选中的目标变化时上报显示名，供右侧面板标注来源。
  // 依赖显示名而不是对象引用，避免列表刷新后同一目标重复上报。
  const selectedLabel = selected ? targetDisplayTitle(selected) : "";
  useEffect(() => {
    if (!selectedLabel) return;
    window.dispatchEvent(
      new CustomEvent("smartlink:ai-context", { detail: { kind: "remote", label: selectedLabel } }),
    );
  }, [selectedLabel]);

  /** 切页签：如果当前选中的目标不属于新协议，就收起右侧详情。 */
  const handleTabChange = (next: RemoteTabKey) => {
    setActiveTab(next);
    setSelectedId((current) => {
      if (current === null) return null;
      const row = api.targets.find((target) => target.id === current);
      return row?.protocol === next ? current : null;
    });
  };

  /** 真发连接：成功后切到会话视图并选中新会话；失败直接显示后端的中文错误。 */
  const handleConnect = async (target: RemoteTarget) => {
    if (connectingRef.current) return;
    connectingRef.current = true;
    setConnectingId(target.id);
    try {
      const sessionId = await remoteApi.open(target.id);
      setPreferredSessionId(sessionId);
      setView("session");
      toast("已发起连接", "success");
    } catch (cause) {
      // 后端错误原文直接交给用户，不吞成「连接失败」；
      // RDP_* 多为远端协商/能力问题，用黄色告警区分，其余按故障红。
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
      // 保存后切到目标所属页签，避免新建 RDP 时左侧仍停在 SSH 看不到结果
      setActiveTab(draft.protocol);
      setSelectedId(id);
      if (editingId === null) {
        toast("已新建会话", "success");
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

  /** 二次确认后删除；成功后刷新列表并清掉选中项。 */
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
    <section
      className={fullscreen ? "panel remote-page is-fullscreen" : "panel remote-page"}
      aria-label="远程控制"
    >
      {/* 面板头：标题 + 协议标签；新建按钮固定在右上 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">远程控制</span>
          <TabStrip active={activeTab} onChange={handleTabChange} />
        </div>
        <div className="panel-actions">
          <Button
            type="button"
            variant="soft"
            aria-pressed={fullscreen}
            title={fullscreen ? "退出全屏（Ctrl+Shift+F）" : "全屏（Ctrl+Shift+F）"}
            onClick={() => setFullscreen((current) => !current)}
          >
            {fullscreen ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
            {fullscreen ? "退出全屏" : "全屏"}
          </Button>
          <Button type="button" variant="primary" className="remote-create-btn" onClick={openCreate}>
            <Plus className="size-4" />
            会话
          </Button>
        </div>
      </div>

      <SplitView
        left={
          <Pane
            title="目标"
            actions={
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={api.loading}
                onClick={() => void api.reload().catch(() => undefined)}
              >
                {api.loading ? "刷新中…" : "刷新"}
              </Button>
            }
          >
            {api.error !== null ? (
              <div className="events-alert" role="alert">
                <span>读取远程目标失败：{api.error}</span>
              </div>
            ) : null}
            {api.loading && api.targets.length === 0 ? (
              <p className="remote-hint">正在读取远程目标…</p>
            ) : visibleTargets.length === 0 ? (
              <EmptyState
                title={
                  api.targets.length === 0
                    ? "还没有保存的远程目标"
                    : `当前 ${activeTab.toUpperCase()} 页签没有目标`
                }
                description={
                  api.targets.length === 0
                    ? "新建一个 SSH 或 RDP 会话，地址与凭据会保存在本机。"
                    : "切换到另一个协议，或新建一个会话。"
                }
                action={
                  <Button type="button" variant="primary" onClick={openCreate}>
                    <Plus className="size-4" />
                    会话
                  </Button>
                }
              />
            ) : (
              <TargetList
                targets={visibleTargets}
                selectedId={selectedId}
                onSelect={setSelectedId}
                onEdit={openEdit}
                onDelete={setDeleteTarget}
              />
            )}
          </Pane>
        }
        right={
          <Pane
            title={view === "session" ? "已打开会话" : "详情"}
            actions={
              <div className="remote-view-switch">
                <Button
                  type="button"
                  size="sm"
                  variant={view === "detail" ? "soft" : "ghost"}
                  onClick={() => setView("detail")}
                >
                  详情
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={view === "session" ? "soft" : "ghost"}
                  onClick={() => setView("session")}
                >
                  会话
                </Button>
              </div>
            }
          >
            {view === "session" ? (
              <SessionPane
                preferredSessionId={preferredSessionId}
                onPreferredConsumed={handlePreferredConsumed}
                connecting={connectingId !== null}
              />
            ) : selected === null ? (
              <EmptyState
                title="从左侧选择一个目标"
                description="选中后在这里查看地址、凭据状态，并编辑或删除目标。"
              />
            ) : (
              <div className="remote-detail">
                <div className="remote-detail-head">
                  <div className="remote-detail-title-block">
                    <h4 className="remote-detail-title">{targetDisplayTitle(selected)}</h4>
                    <div className="remote-detail-sub">
                      <span className={`remote-proto-badge is-${selected.protocol}`}>
                        {protocolLabel(selected.protocol)}
                      </span>
                      <span className="mono">
                        {selected.host}:{selected.port}
                      </span>
                    </div>
                  </div>
                  <div className="remote-detail-actions">
                    <Button
                      type="button"
                      variant="primary"
                      disabled={connectingId !== null}
                      onClick={() => void handleConnect(selected)}
                    >
                      <Play className="size-4" />
                      {connectingId === selected.id ? "连接中…" : "连接"}
                    </Button>
                    <Button type="button" variant="soft" onClick={() => openEdit(selected)}>
                      <Pencil className="size-4" />
                      编辑
                    </Button>
                    <Button
                      type="button"
                      size="icon"
                      variant="danger-soft"
                      title="删除目标"
                      aria-label={`删除 ${targetDisplayTitle(selected)}`}
                      onClick={() => setDeleteTarget(selected)}
                    >
                      <Trash2 className="size-4" />
                    </Button>
                  </div>
                </div>

                <dl className="remote-facts">
                  <div>
                    <dt>主机</dt>
                    <dd className="mono">{selected.host}</dd>
                  </div>
                  <div>
                    <dt>端口</dt>
                    <dd className="mono">{selected.port}</dd>
                  </div>
                  <div>
                    <dt>用户名</dt>
                    <dd className="mono">{selected.username !== "" ? selected.username : "—"}</dd>
                  </div>
                  <div>
                    <dt>凭据</dt>
                    <dd className="remote-cred">
                      <span
                        className={
                          selected.credentialRef !== null ? "remote-cred-dot is-ready" : "remote-cred-dot"
                        }
                        aria-hidden="true"
                      />
                      {selected.credentialRef !== null ? "已存凭据" : "未存凭据"}
                    </dd>
                  </div>
                  <div>
                    <dt>最近使用</dt>
                    <dd>{formatLastUsedLabel(selected.lastUsedAtMs) ?? "从未使用"}</dd>
                  </div>
                </dl>
              </div>
            )}
          </Pane>
        }
      />

      {/* 表单打开时才挂载：key 保证新建与编辑切换时表单状态不会串 */}
      {form !== null ? (
        <TargetForm
          key={form.mode === "edit" ? `edit-${form.target.id}` : "create"}
          target={form.mode === "edit" ? form.target : null}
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
    </section>
  );
}
