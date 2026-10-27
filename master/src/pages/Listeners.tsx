// 监听管理页：真实监听器列表 + 创建 / 启动 / 停止 / 删除。
// 数据来自 teamserver `GET /api/v1/listeners`，写操作走同一套 REST API。
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useEffect, useMemo, useState } from "react";
import { IconInbox, IconRadar, IconWarning } from "../components/icons";
import { DeleteListenerDialog } from "../components/DeleteListenerDialog";
import { ListenerDialog } from "../components/ListenerDialog";
import { ListenerRow } from "../components/ListenerRow";
import { TlsCertDialog } from "../components/TlsCertDialog";
import { useToast } from "../components/ui/toast";
import {
  buildListenerUpdatePayload,
  createListener,
  deleteListener,
  listenerErrorMessage,
  reloadListenerTls,
  startListener,
  stopListener,
  updateListener,
  type ListenerActionKind,
  type ListenerCreateInput,
} from "../lib/listenerActions";
import { formatClock, isListenerRunning } from "../lib/listenerFormat";
import type { ApiListenerSummary } from "../lib/listenerTypes";
import { useListeners } from "../lib/useListeners";
import { useClientPager } from "../lib/useClientPager";
import { Pager } from "../components/Pager";

/** 状态筛选：all=全部、running=运行中、inactive=未运行（含 Created/Stopped/Error）。 */
type StatusFilter = "all" | "running" | "inactive";

/** 页签定义：顺序即界面按钮顺序。 */
const STATUS_TABS: { key: StatusFilter; label: string }[] = [
  { key: "all", label: "全部监听器" },
  { key: "running", label: "运行中" },
  { key: "inactive", label: "未运行" },
];

/** 表头列定义：顺序必须与 ListenerRow 的 <td> 顺序严格一致。 */
const HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-name", label: "监听器" },
  { className: "col-proto", label: "协议" },
  { className: "col-bind", label: "绑定地址" },
  { className: "col-target", label: "回连目标" },
  { className: "col-status", label: "状态" },
  { className: "col-params", label: "运行参数" },
  { className: "col-actions", label: "操作" },
];

export function Listeners() {
  const { listeners, loading, refreshing, error, lastUpdated, refresh, upsertListener, removeListener } =
    useListeners();
  // 全局 Toast：成功/进展/失败三色提示
  const toast = useToast();
  // 当前状态筛选
  const [filter, setFilter] = useState<StatusFilter>("all");
  // 新建弹窗开关
  const [createOpen, setCreateOpen] = useState(false);
  // 创建请求进行中：禁用弹窗提交与关闭
  const [creating, setCreating] = useState(false);
  // 按监听器名记录行内写操作，防止同一行并发点击
  const [pendingActions, setPendingActions] = useState<
    Record<string, ListenerActionKind | undefined>
  >({});
  // 待删除监听器；null 表示确认弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<ApiListenerSummary | null>(null);
  // 编辑弹窗目标；null 表示弹窗关闭
  const [editTarget, setEditTarget] = useState<ApiListenerSummary | null>(null);
  // 证书热加载弹窗目标；null 表示弹窗关闭
  const [tlsTarget, setTlsTarget] = useState<ApiListenerSummary | null>(null);
  // 编辑请求进行中
  const [savingEdit, setSavingEdit] = useState(false);
  // 证书请求进行中
  const [savingTls, setSavingTls] = useState(false);

  // 页签计数：运行中与未运行互斥，全部为两者之和
  const counts = useMemo(() => {
    const running = listeners.filter(isListenerRunning).length;
    return { all: listeners.length, running, inactive: listeners.length - running };
  }, [listeners]);

  // 可见监听器：按状态筛选后的结果
  const visible = useMemo(() => {
    if (filter === "running") {
      return listeners.filter(isListenerRunning);
    }
    if (filter === "inactive") {
      return listeners.filter((listener) => !isListenerRunning(listener));
    }
    return listeners;
  }, [filter, listeners]);

  // 客户端分页：分页条统一放在表格后面的面板脚里
  const pager = useClientPager(visible);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 切换状态页签后回到第一页
  useEffect(() => {
    resetPage();
  }, [filter, resetPage]);

  // 空态判定：筛选后没有数据，或首屏仍在加载
  const isEmpty = visible.length === 0;
  // 只有「已有成功数据、本次刷新失败」时才显示顶部告警条
  const showAlert = error !== null && listeners.length > 0;
  // 从未成功过且当前失败：空态直接展示错误原因
  const errorOnly = error !== null && listeners.length === 0;

  /** 标记或清除某监听器的行内操作状态。 */
  const markPending = (name: string, action: ListenerActionKind | undefined) => {
    setPendingActions((previous) => {
      const next = { ...previous };
      if (action === undefined) {
        delete next[name];
      } else {
        next[name] = action;
      }
      return next;
    });
  };

  /** 创建监听器：成功后才关闭弹窗，失败时保留用户输入。 */
  const handleCreate = async (input: ListenerCreateInput) => {
    setCreating(true);
    try {
      const created = await createListener(input);
      upsertListener(created);
      setCreateOpen(false);
      toast(`监听器 ${created.name} 已创建，处于未启动状态`, "info");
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

  /** 打开编辑弹窗；数据以当前列表为准，避免编辑过期对象。 */
  const handleEditRequest = (name: string) => {
    const target = listeners.find((listener) => listener.name === name);
    if (!target) {
      toast("监听器已不存在，请刷新列表", "warn");
      return;
    }
    setEditTarget(target);
  };

  /**
   * 保存编辑。
   *
   * 提交的是「当前配置深拷贝 + 表单字段覆盖」，headers / uris 等未展示字段
   * 不会被清空；运行中的监听器由 teamserver 负责先停后启。
   */
  const handleEditSubmit = async (input: ListenerCreateInput) => {
    if (editTarget === null || pendingActions[editTarget.name] !== undefined) return;
    const current = editTarget;
    setSavingEdit(true);
    markPending(current.name, "edit");
    try {
      const payload = buildListenerUpdatePayload(current, input);
      const updated = await updateListener(current.name, payload);
      upsertListener(updated);
      setEditTarget(null);
      toast(`监听器 ${current.name} 配置已保存`, "success");
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      setSavingEdit(false);
      markPending(current.name, undefined);
      void refresh();
    }
  };

  /** 打开证书弹窗；只有运行中的 HTTPS 监听器能热加载。 */
  const handleTlsRequest = (name: string) => {
    const target = listeners.find((listener) => listener.name === name);
    if (!target) {
      toast("监听器已不存在，请刷新列表", "warn");
      return;
    }
    const eligible =
      target.protocol === "http" &&
      target.config?.config?.secure === true &&
      isListenerRunning(target);
    if (!eligible) {
      toast("仅运行中的 HTTPS 监听器支持热加载证书", "warn");
      return;
    }
    setTlsTarget(target);
  };

  /** 提交证书热加载：成功只影响后续握手，不重启监听器。 */
  const handleTlsSubmit = async (certPem: string, keyPem: string) => {
    if (tlsTarget === null || pendingActions[tlsTarget.name] !== undefined) return;
    const current = tlsTarget;
    setSavingTls(true);
    markPending(current.name, "tls");
    try {
      await reloadListenerTls(current.name, certPem, keyPem);
      setTlsTarget(null);
      toast("证书已热加载，新握手生效，旧连接不受影响", "success");
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      setSavingTls(false);
      markPending(current.name, undefined);
      void refresh();
    }
  };

  /** 打开删除确认；数据以当前列表为准，避免误删同名旧对象。 */
  const handleDeleteRequest = (name: string) => {
    const target = listeners.find((listener) => listener.name === name);
    if (!target) {
      toast("监听器已不存在，请刷新列表", "warn");
      return;
    }
    setDeleteTarget(target);
  };

  /** 确认删除：teamserver 会先停止运行中的监听器，再移除配置。 */
  const handleDeleteConfirm = async () => {
    if (deleteTarget === null || pendingActions[deleteTarget.name] !== undefined) return;
    const target = deleteTarget;
    markPending(target.name, "delete");
    try {
      await deleteListener(target.name);
      removeListener(target.name);
      setDeleteTarget(null);
      toast(`监听器 ${target.name} 已删除`, "success");
    } catch (err) {
      toast(listenerErrorMessage(err), "error");
    } finally {
      markPending(target.name, undefined);
      void refresh();
    }
  };

  return (
    <section className="panel listener-panel" aria-label="监听管理">
      {/* 面板头：标题 + 状态页签 + 新建按钮 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconRadar className="i-14" /> 监听管理
          </span>
          <div className="segmented" role="tablist" aria-label="按运行状态筛选">
            {STATUS_TABS.map((tab) => (
              <button
                key={tab.key}
                className={filter === tab.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={filter === tab.key}
                onClick={() => setFilter(tab.key)}
              >
                {tab.label}<span className="seg-count">{counts[tab.key]}</span>
              </button>
            ))}
          </div>
        </div>
        <div className="panel-actions">
          <span className="listener-sync">最后同步 {formatClock(lastUpdated)}</span>
          <button type="button" className="btn btn-primary" onClick={() => setCreateOpen(true)}>
            新建监听器
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <div className="listener-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <table className="session-table listener-table">
          <thead>
            <tr>
              {HEADER_COLUMNS.map((column) => (
                <th key={column.className} className={column.className}>
                  {column.label}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {paged.map((listener) => (
              <ListenerRow
                key={listener.name}
                listener={listener}
                pending={pendingActions[listener.name]}
                onStart={(name) => void handleStart(name)}
                onStop={(name) => void handleStop(name)}
                onEdit={handleEditRequest}
                onTls={handleTlsRequest}
                onDelete={handleDeleteRequest}
              />
            ))}
          </tbody>
        </table>

        {/* 空态：加载中 / 加载失败 / 无监听器 / 筛选无结果 */}
        <div className="empty">
          <div className="empty-icon">
            {errorOnly ? (
              <IconWarning className="i-20" />
            ) : loading ? (
              <IconRadar className="i-20" />
            ) : (
              <IconInbox className="i-20" />
            )}
          </div>
          <h3>
            {errorOnly ? "无法加载监听器" : loading ? "正在加载监听器…" : "没有匹配的监听器"}
          </h3>
          <p>
            {errorOnly
              ? error
              : loading
                ? "正在从 teamserver 读取真实配置。"
                : filter === "all"
                  ? "teamserver 当前没有已配置的监听器。"
                  : "切换筛选条件查看其他监听器。"}
          </p>
          {/* 只在首次加载失败时给重试入口；正常空态靠轮询自动恢复 */}
          {errorOnly ? (
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => void refresh()}
              disabled={refreshing}
            >
              重试
            </button>
          ) : null}
        </div>
      </div>

      {/* 面板脚：汇总数 + 状态图例 + 最后同步 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取监听器…"
            : `显示 ${visible.length} 个监听器 · 共 ${listeners.length} 个`}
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
          <span className="foot-sep" aria-hidden="true" />
          <span>最后同步 {formatClock(lastUpdated)}</span>
          <Pager
            total={visible.length}
            limit={pager.limit}
            offset={pager.offset}
            disabled={refreshing}
            onOffsetChange={pager.setOffset}
            onLimitChange={pager.setLimit}
          />
        </div>
      </footer>

      {/* 写操作弹窗：新建与删除确认互斥由各自状态控制 */}
      {createOpen ? (
        <ListenerDialog
          submitting={creating}
          onClose={() => setCreateOpen(false)}
          onSubmit={(input) => void handleCreate(input)}
        />
      ) : null}
      {editTarget !== null ? (
        <ListenerDialog
          mode="edit"
          initial={editTarget}
          submitting={savingEdit}
          onClose={() => setEditTarget(null)}
          onSubmit={(input) => void handleEditSubmit(input)}
        />
      ) : null}
      {tlsTarget !== null ? (
        <TlsCertDialog
          listener={tlsTarget}
          submitting={savingTls}
          onClose={() => setTlsTarget(null)}
          onSubmit={(certPem, keyPem) => void handleTlsSubmit(certPem, keyPem)}
        />
      ) : null}
      {deleteTarget !== null ? (
        <DeleteListenerDialog
          listener={deleteTarget}
          deleting={pendingActions[deleteTarget.name] === "delete"}
          onClose={() => setDeleteTarget(null)}
          onConfirm={() => void handleDeleteConfirm()}
        />
      ) : null}
    </section>
  );
}