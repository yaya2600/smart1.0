// RDP 画面轮询节奏：远端在动就快拉，静止就逐步退避，页面被切到后台就完全停下。
//
// 为什么单独成模块：节奏是纯数值逻辑，塞在组件里只能靠眼睛观察，改一个系数不知道会不会抖；
// 抽出来之后可以用 node --test 把「快档 / 退避 / 封顶」钉死。
// 运行测试：node --experimental-strip-types --test src/lib/framePollSchedule.test.ts

/** 画面在变化时的轮询间隔（毫秒）：33 ≈ 30fps，肉眼能看到连续动作。 */
export const FRAME_POLL_ACTIVE_MS = 33;
/** 静止时的第一档间隔（毫秒）：66 ≈ 15fps，与改造前的固定节奏一致。 */
export const FRAME_POLL_IDLE_START_MS = 66;
/** 静止退避的上限（毫秒）：再慢就会让「远端刚动一下」晚半秒才被发现。 */
export const FRAME_POLL_IDLE_MAX_MS = 500;
/** 从后台恢复时使用的间隔（毫秒）：0 表示立刻补一帧。 */
export const FRAME_POLL_RESUME_MS = 0;

/**
 * 由上一轮的等待时长和「这轮有没有拿到新帧」算出下一轮等待时长。
 *
 * - 拿到新帧：回到 33ms 快档，跟手。
 * - 没拿到新帧：按 2 倍退避，封顶 500ms；从快档起算先得到 66ms，
 *   所以偶尔一个空帧不会把节奏直接砍半。
 * - 传入 0（刚从后台恢复）按快档起算，先补一帧再谈退避。
 */
export function nextFramePollDelay(previousMs: number, hasNewFrame: boolean): number {
  if (hasNewFrame) return FRAME_POLL_ACTIVE_MS;
  // 下限钳到快档：0 或异常小值都按 33ms 起算，避免算出 0 变成忙等。
  const baseMs = Math.min(Math.max(previousMs, FRAME_POLL_ACTIVE_MS), FRAME_POLL_IDLE_MAX_MS);
  return Math.min(baseMs * 2, FRAME_POLL_IDLE_MAX_MS);
}
