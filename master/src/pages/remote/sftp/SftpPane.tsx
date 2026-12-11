// SFTP 面板入口：绑定一条 SSH 会话，首次可见时自动列根目录。
// 会话面板常驻挂载（display 切显隐），所以用 loaded 哨兵保证只自动刷新一次。
import { useEffect, useRef } from "react";
import { SftpBrowser } from "./SftpBrowser";
import { useSftp } from "./useSftp";
import "./sftp.css";

/**
 * SFTP 面板。
 * @param sessionId 后端 SSH 会话 id；由 SessionPane 按会话 key 挂载，不会中途换 id
 * @param active 当前是否为可见子页签；不可见时不做任何自动请求
 */
export function SftpPane({ sessionId, active }: { sessionId: number; active: boolean }) {
  const controller = useSftp(sessionId);
  /** 是否已经拉过首屏；切回 SFTP 页签不重复请求。 */
  const loadedRef = useRef(false);
  // refresh 依赖 path，每次渲染都是新函数；放 ref 让 effect 只跟 active 走。
  const refreshRef = useRef(controller.refresh);
  refreshRef.current = controller.refresh;

  useEffect(() => {
    if (!active || loadedRef.current) return;
    loadedRef.current = true;
    void refreshRef.current("/");
  }, [active]);

  return <SftpBrowser sessionId={sessionId} active={active} controller={controller} />;
}
