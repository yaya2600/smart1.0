# red-cell-client（egui 旧客户端）— 已废弃

> 状态：**DEPRECATED**，仅保留只读参考，不再新增功能、不再修 UI 缺陷。

## 替代品

操作员请使用 `master/`（Tauri 2 + React/TS）。它通过 REST + WebSocket 连接独立
运行的 teamserver（`red-cell` 二进制），功能已覆盖：会话总览、交互终端、文件浏览器、
屏幕流、监听器、Payload、凭证、图谱、操作员、审计、脚本仓库、设置、关于。

## 为什么还留在这里

`docs/PLAN-RUST-REWRITE.md` 的决策是「先标记 deprecated 一个阶段，再物理删除」，
给仍在使用旧客户端的操作员留出迁移窗口。

## 什么时候删除

master 在真机 Tauri 窗口完成一轮完整验收（登录 → 会话 → 命令 → 文件 → 屏幕）后，
单独开一轮改动从 workspace 移除本目录（`Cargo.toml` 的 members / default-members）。
在此之前**不要**修改本目录下的代码。