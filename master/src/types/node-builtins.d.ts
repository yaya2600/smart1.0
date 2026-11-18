// node:test / node:assert 的最小类型声明。
//
// 为什么手写而不引入 @types/node：本项目的前端构建机没有可用的 npm
// 入口（PATH 中无 npm/npx），而 tsc 需要这两个内置模块的声明才能编译
// src/lib/crypto.test.ts。这里只声明测试实际用到的 API 表面，保持零依赖。
//
// 运行时由 Node 24 原生提供，类型声明仅用于静态检查。

declare module "node:test" {
  interface TestContext {
    readonly name: string;
    // node:test 的上下文对象还包含 diagnostic/fullName 等，本项目未使用。
  }
  type TestFn = (context?: TestContext) => void | Promise<void>;
  export function test(name: string, fn: TestFn): void;
  export function test(name: string, options: { skip?: boolean }, fn: TestFn): void;
  // 支持 `import test from "node:test"` 的默认导入写法。
  const testExport: typeof test;
  export default testExport;
  export { testExport as test };
}

declare module "node:assert/strict" {
  export function equal(actual: unknown, expected: unknown, message?: string): void;
  export function notEqual(actual: unknown, expected: unknown, message?: string): void;
  export function deepEqual(actual: unknown, expected: unknown, message?: string): void;
  export function match(value: string, regExp: RegExp, message?: string): void;
  export function notMatch(value: string, regExp: RegExp, message?: string): void;
  export function ok(value: unknown, message?: string): void;
  // Node 的 throws 第二参可以是构造器、正则、校验函数或普通消息；本项目用 RangeError 构造器。
  type ThrowsExpected =
    | RegExp
    | ((error: unknown) => boolean)
    | (new (...args: never[]) => Error)
    | { name?: string; message?: string }
    | string;
  export function throws(fn: () => unknown, expected?: ThrowsExpected, message?: string): void;
  // rejects：断言异步函数（或 Promise）最终以预期原因拒绝。
  // 用法：await assert.rejects(() => taskAgentWith(...), /404/)。
  export function rejects(
    fn: (() => Promise<unknown>) | Promise<unknown>,
    expected?: RegExp | ((err: unknown) => boolean) | { message?: string } | string,
    message?: string,
  ): Promise<void>;
}
