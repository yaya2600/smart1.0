//! 运行时长格式化。
//!
//! v2 为单进程单二进制，界面不再需要解析 teamserver 地址；
//! 这里只保留侧栏信息卡使用的通用时间格式化。

/**
 * 秒 → HH:MM:SS；超过 24 小时继续累加小时数，不截断。
 */
export function formatUptime(totalSeconds: number): string {
  // 负数与小数统一收敛到合法范围，防止异常值渲染成 "-1:60:00"
  const safe = Math.max(0, Math.floor(totalSeconds));
  const pad = (value: number) => String(value).padStart(2, "0");
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  return pad(hours) + ":" + pad(minutes) + ":" + pad(safe % 60);
}