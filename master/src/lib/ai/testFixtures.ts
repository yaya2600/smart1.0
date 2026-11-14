//! AI 契约测试的共享夹具：Tauri 运行时桩、invoke 记录器与会话构造器。
//!
//! 这些工具只服务单测，不进入生产打包。独立成文件有三个原因：
//! 1. 用例文件要保持精简，样板代码不能挤占 300 行上限；
//! 2. invoke 桩必须在任何命令调用之前安装，集中一处便于核对时序；
//! 3. 固定时间戳与最小对象只定义一次，避免各用例口径漂移。
//!
//! 注意：本文件只依赖类型和纯函数，不导入 aiRun 的命令层，
//! 否则命令层会在 window 桩安装之前完成模块求值。
import { applyRunEvents, EMPTY_RUN_STATE } from "./runEvents.ts";
import type {
  AiProvider,
  AiStatus,
  ChatRunState,
  RunEvent,
  RunSnapshot,
  RunStatus,
} from "../aiRunTypes.ts";
import type { AiConversation } from "./chatState/types.ts";

/** 测试用固定时间戳，避免用例依赖系统时钟而出现跨秒抖动。 */
// 固定到 2023-11-14 附近的一个整千毫秒，既不依赖当天日期，
// 又能让「加 1 秒」之类的断言一眼看出差值。
export const NOW = 1_700_000_000_000;

/** 命令层把 invoke 转发到这里；每个命令用例用 mockInvoke 换行为。 */
// 默认处理器返回 undefined：未显式 mock 的命令会拿到空结果，
// 用例因此不会意外依赖上一条用例留下的行为。
let handler: (cmd: string, args: any) => unknown = () => undefined;

/** 已发生的 invoke 调用；用例通过 readCalls 读取，避免直接改内部数组。 */
// 只记录命令名与参数，不记录返回值；返回值由 mockInvoke 单独控制。
let calls: { cmd: string; args: any }[] = [];

// 最小 Tauri 运行时桩：commands.ts 只探测 __TAURI_INTERNALS__ 是否存在。
// 真正的 invoke 转发给 handler，因此测试不需要真实窗口或后端进程。
// localStorage 同样给出空实现，避免状态模块恢复历史时触碰浏览器 API。
// commands.ts 通过 `__TAURI_INTERNALS__` 判断是否处于 Tauri 环境，
// 所以桩只需要提供这一个字段，无需完整模拟窗口对象。
(globalThis as any).window = {
  __TAURI_INTERNALS__: {
    invoke: async (cmd: string, args: any) => handler(cmd, args),
    transformCallback: (cb: unknown) => cb,
  },
  localStorage: {
    getItem: () => null,
    setItem: () => undefined,
    removeItem: () => undefined,
  },
};

/**
 * 换掉 invoke 行为并清空调用记录。
 * @param result 下一次 invoke 的返回值，原样透传给调用方。
 */
// 每次换行为都清空记录：用例之间互不影响，断言只需要看本轮调用。
// result 原样返回，调用方想模拟抛错就传一个 rejected Promise。
export function mockInvoke(result: unknown): void {
  calls = [];
  handler = (cmd, args) => {
    calls.push({ cmd, args });
    return result;
  };
}

/** 读取已记录的 invoke 调用；返回浅拷贝，防止用例意外改动内部记录。 */
// 浅拷贝数组与元素：参数对象本身仍共享，用例不应在断言后修改它。
export function readCalls(): { cmd: string; args: any }[] {
  return calls.map((item) => ({ ...item }));
}

/** 按顺序把事件归并到空状态，得到用于断言的运行态。 */
// 事件归并是纯函数，直接以空状态为起点，避免夹具自己维护状态机。
export function withEvents(events: RunEvent[], nowMs = NOW): ChatRunState {
  return applyRunEvents(EMPTY_RUN_STATE, events, nowMs);
}

/** 构造 text_delta 事件，减少用例里的样板。 */
// seq 必须严格递增，归并层依赖它丢弃重复或乱序事件。
export function delta(seq: number, text: string): RunEvent {
  return { seq, type: "text_delta", text };
}

/** 构造最小快照，只覆盖被测字段；未指定字段取一份稳定的默认值。 */
// 默认值覆盖一个「正在执行、无待确认」的典型快照；
// 用例只传要断言的字段，其余保持稳定。
export function snapshot(overrides: Partial<RunSnapshot>): RunSnapshot {
  return {
    run_id: "run_1",
    operator: "tester",
    session_id: "session_1",
    instruction: "列出 agent",
    provider: "deepseek",
    model: "deepseek-chat",
    status: "running",
    created_at_ms: NOW,
    updated_at_ms: NOW + 1_000,
    output: "",
    error: null,
    pending: null,
    events: [],
    ...overrides,
  };
}

/** 构造供应商目录中的一项；只填被测字段，其余走默认值。 */
// 默认给一个可用、带两个模型的供应商，覆盖最常见的展示分支。
// 需要测试缺密钥时传 available: false 即可。
export function makeProvider(overrides: Partial<AiProvider> = {}): AiProvider {
  return {
    id: "deepseek",
    label: "DeepSeek",
    kind: "openai",
    models: ["deepseek-chat", "deepseek-reasoner"],
    default_model: "deepseek-chat",
    available: true,
    ...overrides,
  };
}

/** 构造状态响应；未指定默认供应商时取目录第一项。 */
// available 由目录推导，避免用例手填后与 providers 自相矛盾。
export function makeStatus(
  providers: AiProvider[],
  defaultProvider: string | null = providers[0]?.id ?? null,
): AiStatus {
  return {
    available: providers.some((provider) => provider.available),
    default_provider: defaultProvider,
    providers,
    knowledge: true,
    auto_distill: true,
  };
}

/** 构造只含指定 run 的会话，供事件桥按 run_id 定位轮次。 */
// 只有一轮：事件桥按 runId 定位轮次，单轮足以覆盖绝大多数断言。
// runId 传 null 可模拟「启动请求已发出但还没拿到 run id」的中间态。
export function makeConversation(runId: string | null, status: RunStatus = "running"): AiConversation {
  return {
    id: "conv_1",
    sessionId: "s-1",
    title: "t",
    input: "",
    turns: [
      {
        id: "turn_1",
        runId,
        instruction: "列出 agent",
        startedAtMs: NOW,
        state: { ...EMPTY_RUN_STATE, status },
        transportError: null,
      },
    ],
    provider: null,
    model: null,
    createdAtMs: NOW,
    updatedAtMs: NOW,
  };
}
