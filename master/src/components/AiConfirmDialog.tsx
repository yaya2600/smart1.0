// 危险动作确认弹窗的对外入口。
//
// 实现已拆分到 `pages/ai/confirm/`：主组件负责状态机与请求，
// ConfirmMeta 负责五格元信息，ConfirmItems 负责摘要与明细。
// 这里只做转导出，保持 `components/AiConfirmDialog` 这个既有引用路径不变，
// 避免调用方因目录调整而改动 import。
export { AiConfirmDialog } from "../pages/ai/confirm/index.tsx";
export type { AiConfirmDialogProps } from "../pages/ai/confirm/index.tsx";
