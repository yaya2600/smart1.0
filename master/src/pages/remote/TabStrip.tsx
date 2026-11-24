// 远程页顶部协议标签：SSH / RDP 两个页签。
// 只负责选中态与回调；切换后页面按 protocol 过滤目标列表。
import { Button } from "../../components/ui/button";

/** 远程页标签键：与 RemoteProtocol 一一对应。 */
export type RemoteTabKey = "ssh" | "rdp";

/** 标签定义：文案固定，顺序固定。 */
const TABS: { key: RemoteTabKey; label: string }[] = [
  { key: "ssh", label: "SSH" },
  { key: "rdp", label: "RDP" },
];

/**
 * 顶部标签条。
 * @param active 当前选中的标签
 * @param onChange 切换回调
 */
export function TabStrip({
  active,
  onChange,
}: {
  active: RemoteTabKey;
  onChange: (key: RemoteTabKey) => void;
}) {
  return (
    <div className="remote-tabstrip" role="tablist" aria-label="远程协议">
      {TABS.map((tab) => (
        <Button
          key={tab.key}
          type="button"
          size="sm"
          variant={tab.key === active ? "soft" : "ghost"}
          className={tab.key === active ? "remote-tab is-active" : "remote-tab"}
          role="tab"
          aria-selected={tab.key === active}
          onClick={() => onChange(tab.key)}
        >
          {tab.label}
        </Button>
      ))}
    </div>
  );
}