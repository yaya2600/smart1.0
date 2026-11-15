// 监听器配置弹窗的实现已拆到 ./listener-dialog/。
// 这里只保留一层再导出，避免 App/页面层的 import 路径出现大范围改动。
// P18b-2 起弹窗同时支持 create 与 edit 两种模式（listener_update 已接线）。
export {
  ListenerDialog,
  type ListenerDialogMode,
  type ListenerDialogProps,
} from "./listener-dialog";
