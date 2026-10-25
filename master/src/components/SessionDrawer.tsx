// 会话详情抽屉：点击列表行后从右侧滑出。
// 逐段对照 pic/index.html 原型 overlay.drawer-overlay（原型 body 第 335-408 行）复刻。
// 四段内容：连接信息 / 会话操作 / 最近活动 / 危险操作。
//
// 所有数据都来自 teamserver：
// - 最近活动：GET /api/v1/audit?agent_id=...
// - 文件浏览、进程列表：下发真实 agent 任务并轮询输出
// - 结束会话：DELETE /api/v1/agents/{id}
import { useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import type { AuditRecord } from "../lib/auditTypes";
import {
  auditActionLabel,
  auditActorRole,
  auditOccurredAgo,
  auditOccurredAt,
  auditParameterSummary,
} from "../lib/auditFormat";
import {
  AUDIT_PAGE_SIZE,
  describeAgentTaskError,
  fetchAgentAudit,
  killAgent,
} from "../lib/sessionActions";
import type { SessionRecord } from "../lib/sessionTypes";
import { screenStreamUnavailableReason, supportsScreenStream } from "../lib/screenCapability";
import {
  canUninstallSession,
  uninstallSession,
  uninstallUnavailableReason,
  type UninstallMode,
} from "../lib/uninstallAgent";
import {
  bootPersistenceUnavailableReason,
  canManageBootPersistence,
  setBootPersistence,
} from "../lib/persistenceAgent";
import { KillSessionDialog } from "./KillSessionDialog";
import { UninstallSessionDialog } from "./UninstallSessionDialog";
import { ProcessListDialog } from "./ProcessListDialog";
import {
  IconClose,
  IconFolder,
  IconList,
  IconMonitor,
  IconPower,
  IconTerminal,
  IconWarning,
} from "./icons";
import { useToast } from "./ui/toast";

/** 抽屉内可打开的子弹窗；null 表示没有弹窗。 */
type DrawerDialog =
  | { kind: "process" }
  | { kind: "kill" }
  | { kind: "uninstall" }
  | null;

/**
 * 会话详情抽屉。
 * @param row 当前展示的会话；为 null 时组件不渲染
 * @param onClose 关闭回调
 * @param onOpenFiles「文件传输」回调，跳转文件传输页并带上目标 agent
 * @param onOpenTerminal「打开控制台」回调，跳转交互终端页并带上目标 agent
 * @param onOpenScreen「屏幕监控」回调，跳转屏幕监控页并带上目标 agent
 */
export function SessionDrawer({
  row,
  onClose,
  onOpenFiles,
  onOpenTerminal,
  onOpenScreen,
}: {
  row: SessionRecord | null;
  onClose: () => void;
  onOpenFiles: (row: SessionRecord) => void;
  onOpenTerminal: (row: SessionRecord) => void;
  onOpenScreen: (row: SessionRecord) => void;
}) {
  const closeBtn = useRef<HTMLButtonElement>(null);
  const show = useToast();

  // 当前打开的子弹窗：进程列表 / 文件浏览 / 结束会话
  const [dialog, setDialog] = useState<DrawerDialog>(null);
  // 结束会话请求是否进行中
  const [killing, setKilling] = useState(false);
  // 卸载命令下发是否进行中
  const [uninstalling, setUninstalling] = useState(false);
  // 开机自启命令下发是否进行中
  const [persisting, setPersisting] = useState(false);

  // 最近活动：null=尚未返回，[]=确实没有记录
  const [activity, setActivity] = useState<AuditRecord[] | null>(null);
  // 最近活动读取失败文案
  const [activityError, setActivityError] = useState<string | null>(null);
  // 最近活动是否正在读取
  const [activityLoading, setActivityLoading] = useState(false);
  // 最近活动重试计数：递增一次就重新请求
  const [activityReload, setActivityReload] = useState(0);

  // 当前 agent 的短 id；row 为 null 时为空串
  const agentId = row?.id ?? "";

  // 打开时自动聚焦关闭按钮（原型 JS 对 #drawerClose 调用 focus）
  useEffect(() => {
    if (row) closeBtn.current?.focus();
  }, [row]);

  // 切换 agent 时清空子弹窗与请求状态，避免把上一个会话的结果带过来
  useEffect(() => {
    setDialog(null);
    setKilling(false);
    setUninstalling(false);
    setPersisting(false);
  }, [agentId]);

  // 读取该 agent 的真实审计记录；卸载或切换 agent 后丢弃迟到响应
  useEffect(() => {
    if (!agentId) return;
    let cancelled = false;
    setActivityLoading(true);
    setActivityError(null);
    setActivity(null);

    void fetchAgentAudit(agentId, AUDIT_PAGE_SIZE)
      .then((page) => {
        if (!cancelled) setActivity(page.items);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setActivityError(describeAgentTaskError(reason));
      })
      .finally(() => {
        if (!cancelled) setActivityLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [agentId, activityReload]);

  // Esc 关闭抽屉；有子弹窗时让子弹窗自己处理，避免一次 Esc 关掉两层
  useEffect(() => {
    if (!row || dialog) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [row, dialog, onClose]);

  // 未选中会话时不渲染，避免残留 DOM 影响 aria 状态
  if (!row) return null;

  const isActive = row.status === "active";
  // 2590 只有 Specter 认识；Archon/Demon/Phantom 只保留 2510 截图能力。
  const screenSupported = supportsScreenStream(row.agent);
  const screenUnavailableReason = screenStreamUnavailableReason(row.agent);

  /**
   * 结束会话：优雅模式只下发退出命令，强制模式立即移除注册表。
   * 成功后关闭抽屉；失败时保留确认弹窗并显示具体原因。
   */
  const handleKill = async (force: boolean) => {
    setKilling(true);
    try {
      await killAgent(row.id, force);
      show(
        force ? "已强制结束会话" : "已下发结束命令，等待 Agent 退出",
        "success",
      );
      setDialog(null);
      onClose();
    } catch (error) {
      show(`结束会话失败：${describeAgentTaskError(error)}`, "error");
    } finally {
      setKilling(false);
    }
  };

  /**
   * 按家族执行卸载。
   *
   * Specter / Phantom / Archon 下发 3010；Demon 下发 CommandExit，
   * 确认停止回调后移除服务端记录。成功文案必须区分两者，避免让操作员
   * 以为 Demon 也删掉了磁盘文件。
   */
  const handleUninstall = async (mode: UninstallMode) => {
    setUninstalling(true);
    try {
      await uninstallSession(row, mode);
      const message =
        row.agent === "Demon"
          ? "已结束 Demon 会话并移除服务端记录；宿主 exe 保留"
          : mode === "full"
            ? `已下发 ${row.agent} 完整卸载命令，Agent 将在回包后退出`
            : "已下发持久化清理命令，Agent 保持运行";
      show(message, "success");
      setDialog(null);
    } catch (error) {
      show(`卸载失败：${describeAgentTaskError(error)}`, "error");
    } finally {
      setUninstalling(false);
    }
  };

  /**
   * 下发 Phantom 开机自启 / 取消自启（3000）。
   *
   * 命令只负责把 `@reboot /usr/local/bin/phantom ...` 写入或移出当前用户
   * 的 crontab；成功入队不代表执行完成，Agent 的真实回包会出现在交互终端。
   * 这里不重建会话，也不修改 teamserver 注册表。
   */
  const handleBootPersistence = async (install: boolean) => {
    setPersisting(true);
    try {
      await setBootPersistence(row.id, install);
      show(
        install
          ? "已下发开机自启命令，重启后 Phantom 会自动回连"
          : "已下发取消开机自启命令",
        "success",
      );
    } catch (error) {
      show(`开机自启命令下发失败：${describeAgentTaskError(error)}`, "error");
    } finally {
      setPersisting(false);
    }
  };

  return (
    <div className="overlay drawer-overlay is-open" aria-hidden="false">
      {/* 点击遮罩关闭 */}
      <div className="drawer-scrim" onClick={onClose} />
      <aside className="drawer" role="dialog" aria-modal="true" aria-labelledby="drawerTitle">
        <header className="drawer-head">
          <div className="drawer-title-wrap">
            <div className="drawer-title-line">
              <span className={isActive ? "status-dot" : "status-dot is-sleep"} aria-hidden="true" />
              <h2 id="drawerTitle">{row.id}</h2>
              <span className={isActive ? "status-pill is-active" : "status-pill is-sleep"}>
                {isActive ? "活跃" : "休眠"}
              </span>
            </div>
            <p className="drawer-sub">
              <span>{row.host}</span>
              <span className="drawer-sub-sep">·</span>
              <span>{row.agent} agent</span>
            </p>
          </div>
          <button className="icon-btn" ref={closeBtn} aria-label="关闭会话详情" onClick={onClose}>
            <IconClose className="i-16" />
          </button>
        </header>

        <div className="drawer-body">
          {/* 连接信息：11 项两列网格（加密套件由协议固定，不再展示） */}
          <section className="drawer-section">
            <h3>连接信息</h3>
            <dl className="info-grid">
              <div><dt>主机</dt><dd>{row.host}</dd></div>
              <div><dt>用户</dt><dd>{row.user}</dd></div>
              <div><dt>域</dt><dd>{row.domain}</dd></div>
              <div><dt>IP 地址</dt><dd className="mono">{row.ip}</dd></div>
              <div><dt>进程</dt><dd>{row.process}</dd></div>
              <div><dt>PID</dt><dd className="mono">{row.pid}</dd></div>
              <div><dt>操作系统</dt><dd>{row.os} · {row.arch}</dd></div>
              <div><dt>权限</dt><dd>{row.perm}</dd></div>
              <div><dt>监听器</dt><dd className="mono">{row.listener}</dd></div>
              <div><dt>首次接入</dt><dd className="mono">{row.firstSeen}</dd></div>
              <div><dt>最后心跳</dt><dd className="mono">{row.heartbeatLabel} · {row.exact}</dd></div>
            </dl>
          </section>

          {/* 会话操作 */}
          <section className="drawer-section">
            <h3>会话操作</h3>
            <button
              className="action-primary"
              onClick={() => {
                onOpenTerminal(row);
                onClose();
              }}
            >
              <IconTerminal className="i-14" />
              打开控制台
              <span className="shortcut">↵</span>
            </button>
            <div className="action-grid">
              <button
                className="action-btn"
                onClick={() => {
                  onOpenFiles(row);
                  onClose();
                }}
                disabled={!isActive}
                title={isActive ? "浏览目标文件系统" : "会话休眠中，等待下次回连后再操作"}
              >
                <IconFolder className="i-14" />
                文件传输
              </button>
              <button
                className="action-btn"
                onClick={() => setDialog({ kind: "process" })}
                disabled={!isActive}
                title={isActive ? "读取目标进程表" : "会话休眠中，等待下次回连后再操作"}
              >
                <IconList className="i-14" />
                进程列表
              </button>
              <button
                className="action-btn"
                onClick={() => {
                  onOpenScreen(row);
                  onClose();
                }}
                disabled={!isActive || !screenSupported}
                title={
                  !isActive
                    ? "会话休眠中，等待下次回连后再操作"
                    : (screenUnavailableReason ?? "查看目标实时桌面")
                }
              >
                <IconMonitor className="i-14" />
                屏幕监控
              </button>
              <button
                className="action-btn"
                onClick={() => void handleBootPersistence(true)}
                disabled={!canManageBootPersistence(row) || persisting}
                title={
                  bootPersistenceUnavailableReason(row) ??
                  "写入 crontab 的 @reboot 行，重启后自动回连"
                }
              >
                <IconPower className="i-14" />
                开机自启
              </button>
            </div>
            {!isActive ? (
              <p className="action-note">会话休眠中，文件与进程操作需等待 Agent 下次回连。</p>
            ) : null}
          </section>

          {/* 最近活动：真实审计记录，按发生时间从新到旧 */}
          <section className="drawer-section">
            <h3>最近活动</h3>
            {activityLoading ? (
              <div className="activity-state" role="status">正在读取最近活动…</div>
            ) : activityError ? (
              <div className="activity-state is-error" role="alert">
                <span>{activityError}</span>
                <button
                  type="button"
                  className="btn btn-soft"
                  onClick={() => setActivityReload((value) => value + 1)}
                >
                  重试
                </button>
              </div>
            ) : activity && activity.length === 0 ? (
              <div className="activity-state">暂无活动记录</div>
            ) : (
              <ul className="activity-list">
                {(activity ?? []).map((record) => (
                  <li key={record.id}>
                    <span
                      className={
                        record.result_status === "success"
                          ? "act-dot is-success"
                          : "act-dot is-failure"
                      }
                      aria-hidden="true"
                    />
                    <span className="act-time" title={auditOccurredAt(record)}>
                      {auditOccurredAgo(record)}
                    </span>
                    <span className="act-text">
                      {auditActionLabel(record.action)}
                      <span className="act-meta">
                        {auditActorRole(record.actor)} · {auditParameterSummary(record.parameters)}
                        {record.result_status === "failure" ? " · 失败" : ""}
                      </span>
                    </span>
                  </li>
                ))}
              </ul>
            )}
            <Link className="activity-more" to="/audit" onClick={onClose}>
              查看全部活动 →
            </Link>
          </section>

          {/* 危险操作 */}
          <section className="drawer-section danger-section">
            <h3>危险操作</h3>
            <button className="danger-btn" onClick={() => setDialog({ kind: "kill" })}>
              <IconWarning className="i-14" />
              结束会话
            </button>
            <button
              className="danger-btn"
              onClick={() => setDialog({ kind: "uninstall" })}
              disabled={!canUninstallSession(row)}
              title={
                uninstallUnavailableReason(row) ??
                (row.agent === "Demon"
                  ? "结束 Demon 会话并移除服务端记录（不删除宿主文件）"
                  : `清理 ${row.agent} 的持久化并删除自身文件`)
              }
            >
              <IconWarning className="i-14" />
              卸载 Agent
            </button>
            <button
              className="danger-btn"
              onClick={() => void handleBootPersistence(false)}
              disabled={!canManageBootPersistence(row) || persisting}
              title={
                bootPersistenceUnavailableReason(row) ??
                "从当前用户 crontab 移除 Phantom 的 @reboot 行"
              }
            >
              <IconPower className="i-14" />
              取消开机自启（Phantom）
            </button>
            <p className="danger-note">
              Phantom 的自启写入当前用户 crontab 的 @reboot 行，取消后重启不会自动回连。
              卸载 Specter 会清理注册表 Run 键、启动目录脚本与 PowerShell profile；
              Phantom 清理 crontab / systemd / shell rc；Archon 无持久化；
              Demon 只结束会话并移除记录，不删除宿主 exe。仅在线会话可用。
            </p>
          </section>
        </div>
      </aside>

      {/* 子弹窗挂在抽屉同级：z-index 由 .modal-overlay 控制，始终盖在抽屉之上 */}
      {dialog?.kind === "process" ? (
        <ProcessListDialog
          agentId={row.id}
          host={row.host}
          onClose={() => setDialog(null)}
        />
      ) : null}
      {dialog?.kind === "kill" ? (
        <KillSessionDialog
          row={row}
          killing={killing}
          onClose={() => setDialog(null)}
          onConfirm={handleKill}
        />
      ) : null}
      {dialog?.kind === "uninstall" ? (
        <UninstallSessionDialog
          row={row}
          uninstalling={uninstalling}
          onClose={() => setDialog(null)}
          onConfirm={handleUninstall}
        />
      ) : null}
    </div>
  );
}
