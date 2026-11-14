// 新建监听器弹窗的实现已拆到 ./listener-dialog/。
// 这里只保留一层再导出，避免 App/页面层的 import 路径出现大范围改动。
// v2 只有 create 模式；编辑能力待 listener_update 命令补齐后再恢复。
export { ListenerDialog, type ListenerDialogProps } from "./listener-dialog";
