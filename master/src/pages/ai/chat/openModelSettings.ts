//! 打开设置页「模型」页签的唯一入口。
//!
//! 走与顶栏齿轮相同的事件：App 负责跳路由，设置页负责选中页签。
//! 单独成模块，避免为了一个函数去 import 整个组件。

/** 打开设置页的模型页签。 */
export function openModelSettings() {
  window.dispatchEvent(new CustomEvent("smartlink:settings:open", { detail: { tab: "model" } }));
}
