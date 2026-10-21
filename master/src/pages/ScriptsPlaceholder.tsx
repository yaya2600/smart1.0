// 脚本仓库占位页：teamserver 当前没有脚本相关 REST 接口。
//
// 这里刻意不渲染任何示例脚本或统计数字，避免把假数据当成真实仓库内容。
// 页面结构与首页会话面板保持一致：白色卡片 + 标题栏 + 空态说明。
import { IconCode, IconInbox } from "../components/icons";

/** 脚本仓库页面。 */
export function ScriptsPlaceholder() {
  return (
    <section className="panel" aria-label="脚本仓库">
      <div className="panel-head">
        <span className="panel-title">
          <IconCode className="i-16" />
          脚本仓库
        </span>
      </div>
      <div className="panel-body">
        {/* 空态：说明当前能力边界，不提供无法生效的操作按钮。 */}
        <div className="empty" style={{ display: "flex", flex: 1 }}>
          <div className="empty-icon">
            <IconInbox className="i-20" />
          </div>
          <h3>脚本仓库尚未接入</h3>
          <p>teamserver 当前没有脚本列表接口，页面不会展示假数据。</p>
        </div>
      </div>
    </section>
  );
}