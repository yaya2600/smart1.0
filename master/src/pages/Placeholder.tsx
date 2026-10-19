// 占位页：v0.3 未实现模块的统一落点，保持同风格骨架，避免死链接。
import { useLocation } from "react-router-dom";

export function Placeholder() {
  const { pathname } = useLocation();
  // 从路由推导模块名，仅用于占位展示
  const title = pathname.replace(/^\//, "");

  return (
    <main className="main">
      <div className="content">
        <section className="panel" aria-label="模块占位">
          <div className="panel-head">
            <span className="panel-title">模块开发中</span>
          </div>
          <div className="panel-body">
            <div className="empty">
              <h3>「{title}」视图将在后续里程碑交付</h3>
              <p>v0.3 范围：会话总览 / 交互终端 / 文件浏览器 / 截图</p>
            </div>
          </div>
        </section>
      </div>
    </main>
  );
}
