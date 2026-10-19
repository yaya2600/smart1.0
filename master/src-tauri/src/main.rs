//! 桌面可执行入口，仅转发到 lib 的 run()，保持与移动端共用运行时组装逻辑。

// 阻止 Windows 发布版弹出控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    master_lib::run()
}
