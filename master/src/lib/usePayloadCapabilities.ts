// 载荷构建能力 hook：页面加载时向 teamserver 查询一次当前主机能力。
//
// 目的：在 Windows teamserver 上提前禁用 Phantom，避免用户选完、填完参数，
// 提交后才收到「无法在 Windows 主机上构建」的报错。请求失败时返回 null，
// 界面按旧行为放行，由服务端继续做最终兜底。
import { useEffect, useRef, useState } from "react";
import { getPayloadCapabilities } from "./payloadActions";
import type { ApiPayloadCapabilities } from "./payloadTypes";

/** 查询当前 teamserver 的构建能力；加载中或查询失败时为 null。 */
export function usePayloadCapabilities(): ApiPayloadCapabilities | null {
  const [capabilities, setCapabilities] = useState<ApiPayloadCapabilities | null>(null);
  // 卸载后禁止写 state，避免 React 警告
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;

    const load = async () => {
      try {
        const next = await getPayloadCapabilities();
        if (!mountedRef.current) return;
        setCapabilities(next);
      } catch {
        // 能力查询失败不阻断构建页：保留服务端的真实错误兜底
        if (!mountedRef.current) return;
        setCapabilities(null);
      }
    };

    void load();
    return () => {
      mountedRef.current = false;
    };
  }, []);

  return capabilities;
}
