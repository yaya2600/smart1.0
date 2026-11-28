// 应用版本号的唯一来源。
//
// 界面状态栏、关于页面都从这里取值，避免同一个版本号在多处硬编码后走样。
// APP_DISPLAY_VERSION 与 pic/index.html 原型的状态栏文案保持一致；
// APP_SEMVER 必须同时等于 master/package.json 与 master/src-tauri/tauri.conf.json
// 的 version 字段，发版时三个地方一起改。

/** 语义版本号，对应 package.json / tauri.conf.json 的 version。 */
export const APP_SEMVER = "1.0.0";

/** 界面展示用的版本号（含产品名），用于状态栏与关于页。 */
export const APP_DISPLAY_VERSION = `SmartLink V${APP_SEMVER}`;
