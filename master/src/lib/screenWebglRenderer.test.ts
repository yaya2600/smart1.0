//! screenWebglRenderer 单元测试：验证 WebGL2 纹理直绘、分辨率变更与 2D 自动回退。
import test from "node:test";
import assert from "node:assert/strict";

import { createScreenCanvasRenderer } from "./screenWebglRenderer.ts";

/** 构造最小 VideoFrame 替身（只关心 displayWidth / displayHeight）。 */
function fakeFrame(width: number, height: number): VideoFrame {
  return { displayWidth: width, displayHeight: height } as unknown as VideoFrame;
}

test("WebGL 不可用时自动回退到 Canvas 2D 并正确调整画布尺寸", () => {
  const draws: Array<{ width: number; height: number }> = [];
  let cleared = false;
  const canvas = {
    width: 0,
    height: 0,
    getContext(kind: string) {
      if (kind !== "2d") return null;
      return {
        drawImage() {
          draws.push({ width: canvas.width, height: canvas.height });
        },
        clearRect() {
          cleared = true;
        },
      };
    },
  } as unknown as HTMLCanvasElement;

  const renderer = createScreenCanvasRenderer(canvas);
  assert.ok(renderer);
  if (!renderer) throw new Error("expected 2d fallback renderer");
  assert.equal(renderer.backend, "2d");

  renderer.draw(fakeFrame(1920, 1080));
  assert.equal(canvas.width, 1920);
  assert.equal(canvas.height, 1080);
  assert.equal(draws.length, 1);

  renderer.clear();
  assert.equal(cleared, true);
  renderer.dispose();
});

test("WebGL2 可用时走纹理直绘、按分辨率刷新 viewport 并清理资源", () => {
  const ops: string[] = [];
  const mockGl = {
    VERTEX_SHADER: 1,
    FRAGMENT_SHADER: 2,
    COMPILE_STATUS: 3,
    LINK_STATUS: 4,
    ARRAY_BUFFER: 5,
    STATIC_DRAW: 6,
    FLOAT: 7,
    TEXTURE0: 8,
    TEXTURE_2D: 9,
    TEXTURE_WRAP_S: 10,
    TEXTURE_WRAP_T: 11,
    TEXTURE_MIN_FILTER: 12,
    TEXTURE_MAG_FILTER: 13,
    CLAMP_TO_EDGE: 14,
    LINEAR: 15,
    UNPACK_FLIP_Y_WEBGL: 16,
    RGBA: 17,
    UNSIGNED_BYTE: 18,
    TRIANGLE_STRIP: 19,
    COLOR_BUFFER_BIT: 20,
    createShader: () => ({}),
    shaderSource: () => {},
    compileShader: () => {},
    getShaderParameter: () => true,
    deleteShader: () => {},
    createProgram: () => ({}),
    attachShader: () => {},
    linkProgram: () => {},
    getProgramParameter: () => true,
    deleteProgram: () => ops.push("deleteProgram"),
    createBuffer: () => ({}),
    deleteBuffer: () => ops.push("deleteBuffer"),
    createTexture: () => ({}),
    deleteTexture: () => ops.push("deleteTexture"),
    useProgram: () => {},
    bindBuffer: () => {},
    bufferData: () => {},
    getAttribLocation: (_p: unknown, name: string) => (name === "a_pos" ? 0 : 1),
    enableVertexAttribArray: () => {},
    vertexAttribPointer: () => {},
    activeTexture: () => {},
    bindTexture: () => {},
    texParameteri: () => {},
    pixelStorei: () => {},
    getUniformLocation: () => ({}),
    uniform1i: () => {},
    clearColor: () => {},
    viewport: (_x: number, _y: number, w: number, h: number) => ops.push(`viewport:${w}x${h}`),
    texImage2D: () => ops.push("texImage2D"),
    drawArrays: () => ops.push("drawArrays"),
    clear: () => ops.push("clear"),
  };

  const canvas = {
    width: 0,
    height: 0,
    getContext(kind: string) {
      return kind === "webgl2" ? mockGl : null;
    },
    addEventListener: () => {},
    removeEventListener: () => {},
  } as unknown as HTMLCanvasElement;

  const renderer = createScreenCanvasRenderer(canvas);
  assert.ok(renderer);
  if (!renderer) throw new Error("expected webgl2 renderer");
  assert.equal(renderer.backend, "webgl2");

  renderer.draw(fakeFrame(1280, 720));
  renderer.draw(fakeFrame(1280, 720));
  renderer.draw(fakeFrame(1920, 1080));
  renderer.clear();
  renderer.dispose();

  // 相同分辨率不重复切 viewport，分辨率变化时更新 viewport。
  assert.deepEqual(ops, [
    "viewport:1280x720",
    "texImage2D",
    "drawArrays",
    "texImage2D",
    "drawArrays",
    "viewport:1920x1080",
    "texImage2D",
    "drawArrays",
    "clear",
    "deleteTexture",
    "deleteBuffer",
    "deleteProgram",
  ]);
});
