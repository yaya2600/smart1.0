/**
 * SSH 终端尺寸上报护栏（W15）。
 *
 * 两个独立约束：
 * 1. 容器尚未布局（`display: none` 或 `0×0`）时绝不 fit 也不上报，避免把 xterm 默认的
 *    `24×80` 假尺寸推给远端 sshd；
 * 2. 相同行列去重，但一旦 `sshResize` RPC 失败就清掉对应记录（不覆盖已被更新的新尺寸），
 *    确保切回标签或下次布局时能自动重试。
 */

/** 容器是否具备有效可视尺寸；任一维 ≤ 0 说明处于隐藏态或尚未完成排版。 */
export function canMeasureTerminalHost(width: number, height: number): boolean {
  return Number.isFinite(width) && Number.isFinite(height) && width > 0 && height > 0;
}

/** 记录最近一次上报给远端的 PTY 行列，用于去重与失败回滚重试。 */
export class TerminalSizeTracker {
  private sentRows = -1;
  private sentCols = -1;

  /**
   * 尝试登记一次尺寸上报；非法值或与上次已报一致时返回 `false`，需要发 RPC 时返回 `true`。
   */
  beginReport(rows: number, cols: number): boolean {
    if (rows <= 0 || cols <= 0) return false;
    if (rows === this.sentRows && cols === this.sentCols) return false;
    this.sentRows = rows;
    this.sentCols = cols;
    return true;
  }

  /**
   * 上报失败时回滚去重槽位，让下次可见/缩放重新发送。
   * 仅当当前槽位仍是这次失败的 `(rows, cols)` 时回滚，避免误清更新的在途尺寸。
   */
  rollbackFailure(rows: number, cols: number): void {
    if (this.sentRows === rows && this.sentCols === cols) {
      this.sentRows = -1;
      this.sentCols = -1;
    }
  }
}
