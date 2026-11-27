// 会话总览右侧的会话坞：承载已打开的 SSH 终端 / RDP 画面。
// 不持有会话状态，取数轮询全部在 SessionPane 内，切换全屏只改变外层布局类。
import { Maximize2, Minimize2 } from "lucide-react";
import { Button } from "../../../components/ui/button";
import { SessionPane } from "../../../components/remote/SessionPane";

export interface OverviewDockProps {
  /** 刚建立的会话 id；SessionPane 消费后回调清空 */
  sessionId: number | null;
  /** 消费待选会话 id */
  onConsumed: () => void;
  /** 是否正在 remote_open；为真时先显示骨架而不是空态 */
  connecting: boolean;
  /** 是否处于全屏布局 */
  fullscreen: boolean;
  /** 切换全屏 */
  onToggleFullscreen: () => void;
  /** 远程目标右键「文件管理」时直接落到 SFTP，其余情况默认终端 */
  initialTab?: "terminal" | "sftp";
}

/** 渲染会话坞。 */
export function OverviewDock({
  sessionId,
  onConsumed,
  connecting,
  fullscreen,
  onToggleFullscreen,
  initialTab,
}: OverviewDockProps) {
  return (
    <>
      <div className="overview-dock-head">
        <span>会话</span>
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          aria-label={fullscreen ? "退出全屏" : "全屏"}
          title={fullscreen ? "退出全屏（Ctrl+Shift+F）" : "全屏（Ctrl+Shift+F）"}
          onClick={onToggleFullscreen}
        >
          {fullscreen ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
        </Button>
      </div>
      <div className="overview-dock-body">
        <SessionPane
          preferredSessionId={sessionId}
          onPreferredConsumed={onConsumed}
          connecting={connecting}
          initialTab={initialTab}
        />
      </div>
    </>
  );
}