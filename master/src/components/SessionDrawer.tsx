// 会话详情抽屉：点击列表行后从右侧滑出。
// 逐段对照 pic/index.html 原型 overlay.drawer-overlay（原型 body 第 335-408 行）复刻。
// 四段内容：连接信息 12 项 / 会话操作 3 个入口 / 最近活动 3 条 / 危险操作 1 个。
// M1 操作按钮只发 Toast 提示；M2 分别跳转控制台、文件浏览、进程列表三个子页面。
import { useEffect, useRef } from "react";
import type { SessionRecord } from "../data/mockSessions";
import { IconClose, IconFolder, IconList, IconTerminal, IconWarning } from "./icons";
import { useToast } from "./ui/toast";

/** 抽屉挂载层 z-index 与关闭动画由 CSS .overlay.is-open 控制。 */
const CRYPTO_SUITE = "AES-256-CTR";

/**
 * 会话详情抽屉。
 * @param row 当前展示的会话；为 null 时组件不渲染
 * @param onClose 关闭回调
 * @param onOpenTerminal「打开控制台」回调，跳转交互终端页并带上目标 agent
 */
export function SessionDrawer({
  row,
  onClose,
  onOpenTerminal,
}: {
  row: SessionRecord | null;
  onClose: () => void;
  onOpenTerminal: (row: SessionRecord) => void;
}) {
  const closeBtn = useRef<HTMLButtonElement>(null);
  const show = useToast();

  // 打开时自动聚焦关闭按钮（原型 JS 对 #drawerClose 调用 focus）
  useEffect(() => {
    if (row) closeBtn.current?.focus();
  }, [row]);

  // Esc 关闭抽屉（原型全局键委托，只关最上层）
  useEffect(() => {
    if (!row) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [row, onClose]);

  // 未选中会话时不渲染，避免残留 DOM 影响 aria 状态
  if (!row) return null;

  const isActive = row.status === "active";

  // 会话操作：M1 只做 Toast 反馈
  const runAction = (label: string) => {
    show(label + " 功能将在 M2 接入 teamserver 后开放", "info");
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
          {/* 连接信息：12 项两列网格 */}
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
              <div><dt>加密</dt><dd>{CRYPTO_SUITE}</dd></div>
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
              <button className="action-btn" onClick={() => runAction("文件浏览")}>
                <IconFolder className="i-14" />
                文件浏览
              </button>
              <button className="action-btn" onClick={() => runAction("进程列表")}>
                <IconList className="i-14" />
                进程列表
              </button>
            </div>
          </section>

          {/* 最近活动：第一条按当前状态动态生成，后两条固定文案 */}
          <section className="drawer-section">
            <h3>最近活动</h3>
            <ul className="activity-list">
              <li>
                <span className="act-dot is-accent" aria-hidden="true" />
                <span className="act-time">{row.exact}</span>
                <span className="act-text">
                  {isActive ? "心跳正常" : "等待回连"} · 睡眠 {row.sleep}s / 抖动 {row.jitter}%
                </span>
              </li>
              <li>
                <span className="act-dot" aria-hidden="true" />
                <span className="act-time">{row.exact}</span>
                <span className="act-text">监听器 {row.listener} 转发正常</span>
              </li>
              <li>
                <span className="act-dot" aria-hidden="true" />
                <span className="act-time">--:--:--</span>
                <span className="act-text">Agent 注册完成 · {row.agent} · {row.arch}</span>
              </li>
            </ul>
          </section>

          {/* 危险操作 */}
          <section className="drawer-section danger-section">
            <h3>危险操作</h3>
            <button className="danger-btn" onClick={() => runAction("结束会话")}>
              <IconWarning className="i-14" />
              结束会话
            </button>
            <p className="danger-note">将终止 Agent 进程并释放当前会话，无法撤销。</p>
          </section>
        </div>
      </aside>
    </div>
  );
}
