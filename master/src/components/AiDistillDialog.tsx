// 兼容层：蒸馏弹窗的实现已按职责拆到 src/pages/ai/distill/ 下。
//
// 保留本文件的原因：对话页（pages/ai/chat/index.tsx）和仓库外可能的引用
// 都从 `components/AiDistillDialog` 取组件，直接改导入路径会把拆分成本
// 转嫁给调用方。这里只做 re-export，不放任何实现。
//
// 拆分后的文件分工：
// - pages/ai/distill/index.tsx        组件入口，拼装 JSX；
// - pages/ai/distill/useDistillState.ts 状态机与副作用；
// - pages/ai/distill/DialogChrome.tsx 顶栏、底栏；
// - pages/ai/distill/StatusBlock.tsx  加载 / 失败 / 空结果；
// - pages/ai/distill/CandidateList.tsx 候选勾选列表；
// - lib/ai/distill/request.ts         请求与错误中文化；
// - lib/ai/distill/selection.ts       勾选纯函数；
// - lib/ai/distill/types.ts           入参与阶段类型。

export { AiDistillDialog } from "../pages/ai/distill/index.tsx";
export type { AiDistillDialogProps } from "../lib/ai/distill/types";
