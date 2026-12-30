// 监听管理页（v2）：列表 / 状态筛选 / 分页 / 新建 / 编辑 / 启动 / 停止 / 删除 / 证书热加载。
//
// 数据与写操作全部走 Tauri command（见 lib/commands.ts）：
// - listener_list       → useListeners（首屏拉取 + 周期刷新）
// - listener_create     → listenerActions.createListener
// - listener_toggle     → listenerActions.startListener / stopListener
// - listener_update     → listenerActions.updateListener（编辑弹窗保存）
// - listener_delete     → listenerActions.deleteListener（运行中的由 Core 先停止）
// - listener_reload_tls → listenerActions.reloadListenerTls（仅运行中的 HTTPS）
// 五个写命令与一个读命令全部接线；表格与空态拆到 ListenerTable.tsx，本文件只保留页面编排。
import { useEffect, useMemo, useState } from "react";
import { Button } from "../../components/ui/button";
import { PanelActions, PanelHeader, PanelTitle, PanelTitleGroup } from "../../components/ui/panel-header";
import { ToolbarSelect } from "../../components/ui/toolbar";
import { DeleteListenerDialog } from "../../components/DeleteListenerDialog";
import { IconRadar } from "../../components/icons";
import { ListenerDialog } from "../../components/ListenerDialog";
import { Pager } from "../../components/Pager";
import { TlsCertDialog } from "../../components/TlsCertDialog";
import { useToast } from "../../components/ui/toast";
import {
  buildListenerPayload,
  createListener,
  deleteListener,
  listenerErrorMessage,
  listenerToCreateInput,
  reloadListenerTls,
  startListener,
  stopListener,
  updateListener,
  type ListenerActionKind,
  type ListenerCreateInput,
} from "../../lib/listenerActions";
import { listenerExportTlsCert } from "../../lib/commands";
import { isListenerRunning } from "../../lib/listenerFormat";
import type { ApiListenerSummary } from "../../lib/listenerTypes";
import { useClientPager } from "../../lib/useClientPager";
import { useListeners } from "../../lib/useListeners";
import { ListenerTable, type StatusFilter } from "./ListenerTable";

import { Alert } from "../../components/ui/alert";
/** 页签定义：顺序即界面按钮顺序。 */
const STATUS_TABS: { key: StatusFilter; label: string }[] = [
  { key: "all", label: "全部监听器" },
  { key: "running", label: "运行中" },
  { key: "inactive", label: "未运行" },
];

export function Listeners({ embedded = false }: { embedded?: boolean }) {
  const { listeners, loading, refreshing, error, refresh, upsertListener, removeListener } = useListeners();
  // 全局 Toast：成功/进展/失败三色提示
  const toast = useToast();
  // 当前状态筛选
  const [filter, setFilter] = useState<StatusFilter>("all");
  // 新建弹窗开关
  const [createOpen, setCreateOpen] = useState(false);
  // 创建请求进行中：禁用弹窗提交与关闭
  const [creating, setCreating] = useState(false);
  // 按监听器名记录行内写操作，防止同一行并发点击
  const [pendingActions, setPendingActions] = useState<Record<string, ListenerActionKind | undefined>>({});
  // 删除确认弹窗的目标监听器；null 表示弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<ApiListenerSummary | null>(null);
  // 证书热加载弹窗的目标监听器；null 表示弹窗关闭
  const [tlsTarget, setTlsTarget] = useState<ApiListenerSummary | null>(null);
  // 删除请求进行中：禁用确认按钮，避免重复提交
  const [deleting, setDeleting] = useState(false);
  // 证书提交进行中：禁用弹窗提交与关闭
  const [reloading, setReloading] = useState(false);
  // 编辑弹窗的目标监听器；null 表示弹窗关闭
  const [editTarget, setEditTarget] = useState<ApiListenerSummary | null>(null);
  // 编辑保存进行中：禁用弹窗提交与关闭
  const [editing, setEditing] = useState(false);

  // 页签计数：运行中与未运行互斥，全部为两者之和
  const counts = useMemo(() => {
    const running = listeners.filter(isListenerRunning).length;
    return { all: listeners.length, running, inactive: listeners.length - running };
  }, [listeners]);

  // 可见监听器：按状态筛选后的结果
  const visible = useMemo(() => {
    if (filter === "running") return listeners.filter(isListenerRunning);
    if (filter === "inactive") return listeners.filter((listener) => !isListenerRunning(listener));
    return listeners;
  }, [filter, listeners]);

  // 客户端分页：分页条统一放在表格后面的面板脚里
  const pager = useClientPager(visible);
  const resetPage = pager.reset;

  // 切换状态页签后回到第一页
  useEffect(() => {
    resetPage();
  }, [filter, resetPage]);

  // 只有「已有成功数据、本次刷新失败」时才显示顶部告警条
  const showAlert = error !== null && listeners.length > 0;
  // 从未成功过且当前失败：空态直接展示错误原因
  const errorOnly = error !== null && listeners.length === 0;

  /** 标记或清除某监听器的行内操作状态。 */
  const markPending = (name: string, action: ListenerActionKind | undefined) => {
    setPendingActions((previous) => ({ ...previous, [name]: action }));
  };

  /** 新建监听器：成功后插入新行并立刻刷新整表。 */
  const handleCreate = async (input: ListenerCreateInput) => {
    setCreating(true);
    try {
      const created = await createListener(input);
      upsertListener(created);
      setCreateOpen(false);
      toast(`监听器 ${created.name} 已创建，请手动启动`, "success");
      void refresh();
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      setCreating(false);
    }
  };

  /** 启动监听器：先用响应摘要就地更新，再异步刷新整表。 */
  const handleStart = async (name: string) => {
    if (pendingActions[name] !== undefined) return;
    markPending(name, "start");
    try {
      const updated = await startListener(name);
      upsertListener(updated);
      toast(`监听器 ${name} 已启动`, "success");
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      markPending(name, undefined);
      void refresh();
    }
  };

  /** 停止监听器：运行中的监听器停止后端口会被释放。 */
  const handleStop = async (name: string) => {
    if (pendingActions[name] !== undefined) return;
    markPending(name, "stop");
    try {
      const updated = await stopListener(name);
      upsertListener(updated);
      toast(`监听器 ${name} 已停止`, "success");
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      markPending(name, undefined);
      void refresh();
    }
  };

  /** 打开删除确认弹窗。 */
  const openDelete = (listener: ApiListenerSummary) => {
    setDeleteTarget(listener);
  };

  /** 打开证书热加载弹窗。 */
  const openReloadTls = (listener: ApiListenerSummary) => {
    setTlsTarget(listener);
  };

  /** 打开编辑弹窗：初始值由当前摘要反填，名称在弹窗里只读。 */
  const openEdit = (listener: ApiListenerSummary) => {
    setEditTarget(listener);
  };

  /** 一键复制证书 SHA-256 指纹到剪贴板。 */
  const handleCopyFingerprint = async (listener: ApiListenerSummary, fingerprint: string) => {
    try {
      await navigator.clipboard.writeText(fingerprint);
      toast(`已复制 ${listener.name} 证书 SHA-256 指纹`, "info");
    } catch (err) {
      toast(`复制指纹失败：${listenerErrorMessage(err)}`, "error");
    }
  };

  /** 一键导出 HTTPS 监听器的 PEM 证书到本地磁盘。 */
  const handleExportCert = async (listener: ApiListenerSummary) => {
    try {
      const result = await listenerExportTlsCert(listener.name);
      if (result.saved) {
        toast(`证书已导出：${result.path ?? `${listener.name}.crt`}`, "info");
      }
    } catch (err) {
      toast(`导出证书失败：${listenerErrorMessage(err)}`, "error");
    }
  };

  /** 确认删除：Core 会先停止运行中的监听器，再做永久删除。 */
  const handleDelete = async () => {
    const target = deleteTarget;
    if (!target || deleting) return;
    setDeleting(true);
    markPending(target.name, "delete");
    try {
      const result = await deleteListener(target.name);
      // 立即从列表移除，避免等待下一轮轮询
      removeListener(result.name);
      toast(`监听器 ${result.name} 已删除`, "success");
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      markPending(target.name, undefined);
      setDeleting(false);
      setDeleteTarget(null);
      void refresh();
    }
  };

  /** 提交证书：热加载只影响后续握手，已建立的 agent 连接不变。 */
  const handleReloadTls = async (certPem: string, keyPem: string) => {
    const target = tlsTarget;
    if (!target || reloading) return;
    setReloading(true);
    markPending(target.name, "reload");
    try {
      const result = await reloadListenerTls(target.name, certPem, keyPem);
      toast(`监听器 ${result.name} 证书已热加载`, "success");
      setTlsTarget(null);
      void refresh();
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      setReloading(false);
      markPending(target.name, undefined);
    }
  };

  /** 保存编辑：用原配置铺底，只覆盖表单暴露的字段；运行中的监听器由 Core 停→换→启。 */
  const handleUpdate = async (input: ListenerCreateInput) => {
    const target = editTarget;
    if (!target || editing) return;
    setEditing(true);
    markPending(target.name, "update");
    try {
      const updated = await updateListener(target.name, buildListenerPayload(input, target.config?.config));
      upsertListener(updated);
      toast(`监听器 ${target.name} 配置已保存`, "success");
      setEditTarget(null);
      void refresh();
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      setEditing(false);
      markPending(target.name, undefined);
    }
  };

  return (
    <section className={embedded ? "embedded-panel listener-panel" : "panel listener-panel"} aria-label="监听管理">
      {/* 面板头：标题 + 状态页签 + 新建按钮 */}
      <PanelHeader className={embedded ? "px-4" : undefined}>
        <PanelTitleGroup>
          {embedded ? null : (
            <PanelTitle>
              <IconRadar className="i-14" /> 监听管理
            </PanelTitle>
          )}
          <ToolbarSelect
            value={filter}
            options={STATUS_TABS.map((tab) => ({
              value: tab.key,
              label: `${tab.label} (${counts[tab.key] ?? 0})`,
            }))}
            onChange={(value) => setFilter(value as StatusFilter)}
            ariaLabel="按运行状态筛选"
            title="按运行状态筛选监听器"
          />
        </PanelTitleGroup>
        <PanelActions className="gap-2.5">
          <Button variant="primary" type="button" onClick={() => setCreateOpen(true)}>
            新建监听器
          </Button>
        </PanelActions>
      </PanelHeader>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <Alert role="alert">
          <span>刷新失败，显示上次成功数据：{error}</span>
        </Alert>
      ) : null}

      <ListenerTable
        listeners={pager.slice}
        totalVisible={visible.length}
        loading={loading}
        errorOnly={errorOnly}
        error={error}
        filter={filter}
        refreshing={refreshing}
        pendingActions={pendingActions}
        onStart={(name) => void handleStart(name)}
        onStop={(name) => void handleStop(name)}
        onEdit={openEdit}
        onDelete={openDelete}
        onReloadTls={openReloadTls}
        onCopyFingerprint={(listener, fp) => void handleCopyFingerprint(listener, fp)}
        onExportCert={(listener) => void handleExportCert(listener)}
        onRetry={() => void refresh()}
        onCreate={() => setCreateOpen(true)}
        onClearFilter={() => setFilter("all")}
      />

      <footer className="panel-foot">
        <span>
          {loading ? "正在读取监听器…" : `显示 ${visible.length} 个监听器 · 共 ${listeners.length} 个`}
        </span>
        <div className="foot-meta">
          <span className="legend-item is-active">
            <i className="legend-dot" aria-hidden="true" />
            运行中 {counts.running}
          </span>
          <span className="legend-item is-sleep">
            <i className="legend-dot is-sleep" aria-hidden="true" />
            未运行 {counts.inactive}
          </span>
          {/* 0 行时整条分页器连分隔线一起隐藏：显示「第 1 / 1 页 · 共 0 页」只会制造噪音。 */}
          {visible.length > 0 ? (
            <>
              <span className="foot-sep" aria-hidden="true" />
              <Pager
                total={visible.length}
                limit={pager.limit}
                offset={pager.offset}
                disabled={refreshing}
                onOffsetChange={pager.setOffset}
                onLimitChange={pager.setLimit}
              />
            </>
          ) : null}
        </div>
      </footer>

      {/* 新建弹窗：创建后处于未启动状态 */}
      {createOpen ? (
        <ListenerDialog
          submitting={creating}
          onClose={() => setCreateOpen(false)}
          onSubmit={(input) => void handleCreate(input)}
        />
      ) : null}

      {/* 编辑弹窗：回填当前配置，保存时整体替换（运行中的由 Core 停→换→启） */}
      {editTarget ? (
        <ListenerDialog
          key={editTarget.name}
          mode="edit"
          initial={listenerToCreateInput(editTarget)}
          submitting={editing}
          onClose={() => setEditTarget(null)}
          onSubmit={(input) => void handleUpdate(input)}
        />
      ) : null}

      {/* 删除确认：写操作不可撤销，必须二次确认 */}
      {deleteTarget ? (
        <DeleteListenerDialog
          listener={deleteTarget}
          deleting={deleting}
          onClose={() => setDeleteTarget(null)}
          onConfirm={() => void handleDelete()}
        />
      ) : null}

      {/* 证书热加载：只对运行中的 HTTPS 监听器开放 */}
      {tlsTarget ? (
        <TlsCertDialog
          listener={tlsTarget}
          submitting={reloading}
          onClose={() => setTlsTarget(null)}
          onSubmit={(certPem, keyPem) => void handleReloadTls(certPem, keyPem)}
        />
      ) : null}
    </section>
  );
}
