//! 连接配置 → 界面展示信息（协议、主机、端口）。
//! 侧栏信息卡与底部状态栏共用同一套解析结果，避免两处各写一份导致显示不一致。

/** 解析后的连接端点信息。 */
export interface EndpointInfo {
  /** 协议名（小写）：http / https */
  scheme: string;
  /** 协议徽标文案（大写）：HTTP / HTTPS */
  tag: string;
  /** 主机名或 IP；URL 非法时原样返回配置值 */
  host: string;
  /** 端口；URL 未显式给出时按协议默认端口补全 */
  port: string;
}

/** 协议默认端口：URL 省略端口时用于补全展示。 */
const DEFAULT_PORTS: Record<string, string> = {
  http: "80",
  https: "443",
};

/**
 * 秒 → HH:MM:SS；超过 24 小时继续累加小时数，不截断。
 * 侧栏身份卡与底部状态栏共用，避免两处格式不一致。
 */
export function formatUptime(totalSeconds: number): string {
  // 负数与小数统一收敛到合法范围，防止异常值渲染成 "-1:60:00"
  const safe = Math.max(0, Math.floor(totalSeconds));
  const pad = (value: number) => String(value).padStart(2, "0");
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  return pad(hours) + ":" + pad(minutes) + ":" + pad(safe % 60);
}

/**
 * 解析连接地址。
 * 解析失败时回落到「按 HTTPS 展示原始地址」，保证界面不出现空白信息卡。
 */
export function parseEndpoint(baseUrl: string): EndpointInfo {
  try {
    const url = new URL(baseUrl);
    const scheme = url.protocol.replace(":", "").toLowerCase();
    return {
      scheme,
      tag: scheme.toUpperCase(),
      host: url.hostname || baseUrl,
      port: url.port || DEFAULT_PORTS[scheme] || "",
    };
  } catch {
    // 地址尚未配置成合法 URL：原样展示，端口留空
    return { scheme: "https", tag: "HTTPS", host: baseUrl, port: "" };
  }
}
