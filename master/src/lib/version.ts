// 应用版本号的唯一来源。
//
// 界面状态栏、关于页面都从这里取值，避免同一个版本号在多处硬编码后走样。
// APP_DISPLAY_VERSION 与 pic/index.html 原型的状态栏文案保持一致；
// APP_SEMVER 必须同时等于 master/package.json 与 master/src-tauri/tauri.conf.json
// 的 version 字段，发版时三个地方一起改。

/** 语义版本号，对应 package.json / tauri.conf.json 的 version。 */
export const APP_SEMVER = "1.0.0";

/**
 * 构建时间戳，由 vite.config.ts 的 define 在构建期注入。
 * dev 模式下同样会注入；若缺失则回退为 "dev"，避免界面报错。
 */
declare const __BUILD_STAMP__: string;

/** 当前二进制的构建时间（MM-DD HH:mm，北京时间）。 */
export const APP_BUILD_STAMP =
  typeof __BUILD_STAMP__ === "string" ? __BUILD_STAMP__ : "dev";

/** 界面展示用的版本号（含产品名与构建时间），用于关于页与悬停提示。 */
export const APP_DISPLAY_VERSION = `SmartLink V${APP_SEMVER} · ${APP_BUILD_STAMP}`;

/** 状态栏精简版本号（仅语义版本），构建时间放 tooltip 避免占宽。 */
export const APP_SHORT_VERSION = `v${APP_SEMVER}`;
