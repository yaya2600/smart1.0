// 载荷构建能力 hook：进入构建页时向本机 Core 查询一次当前主机能力。
//
// 目的：在 Windows 主机上提前禁用 Phantom，避免用户选完、填完参数，
// 提交后才收到「无法在 Windows 主机上构建」的报错。请求失败时返回 null，
// 界面按旧行为放行，由服务端继续做最终兜底。
//
// 为什么额外暴露 refresh：能力是「查一次」的结果，用户可能在本程序运行期间
// 才装好 zig 或写好 ZIG 环境变量。打开新建弹窗时重查一次，用户不用重启程序
// 就能看到 Phantom 从灰变亮。
import { useCallback, useEffect, useRef, useState } from "react";
import { getPayloadCapabilities } from "./payloadActions";
import type { ApiPayloadCapabilities } from "./payloadTypes";

/** 能力查询结果与手动重查入口。 */
export interface PayloadCapabilitiesState {
  /** 当前主机能力；查询中或失败时为 null（界面按可构建处理） */
  capabilities: ApiPayloadCapabilities | null;
  /** 重新查询一次；打开新建弹窗时调用 */
  refresh: () => void;
}

/** 查询当前本机 Core 的构建能力，并提供手动重查。 */
export function usePayloadCapabilities(): PayloadCapabilitiesState {
  const [capabilities, setCapabilities] = useState<ApiPayloadCapabilities | null>(null);
  // 卸载后禁止写 state，避免 React 警告
  const mountedRef = useRef(true);
  // 重查计数：自增即触发一次查询，避免把 load 函数塞进依赖数组
  const [reloadToken, setReloadToken] = useState(0);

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
  }, [reloadToken]);

  const refresh = useCallback(() => {
    setReloadToken((token) => token + 1);
  }, []);

  return { capabilities, refresh };
}
