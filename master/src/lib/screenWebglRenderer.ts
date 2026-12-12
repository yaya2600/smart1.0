//! 远程桌面画布零拷贝渲染器：优先 WebGL2/WebGL 纹理直绘，不可用时自动退回 Canvas 2D。
//!
//! 为什么优先 WebGL：Chromium/WebView2 中硬件解码产出的 `VideoFrame` 位于 GPU 显存，
//! 通过 `gl.texImage2D(..., frame)` 可走 ANGLE/D3D11 纹理共享直绘，避免 2D 上下文在
//! 部分驱动或缩放比例下触发显存回读与合成拷贝；高帧率（60/90 fps）下 CPU 与合成延迟更低。

/** 渲染器后端类型，便于排障与单测断言。 */
export type ScreenRendererBackend = "webgl2" | "webgl" | "2d";

/** 画布渲染器统一接口，屏蔽 WebGL 与 2D 的绘制、清屏与资源释放差异。 */
export interface ScreenCanvasRenderer {
  /** 当前实际使用的渲染后端。 */
  readonly backend: ScreenRendererBackend;
  /** 把一帧解码后的 `VideoFrame` 绘制到画布（调用方仍负责 `frame.close()`）。 */
  draw(frame: VideoFrame): void;
  /** 清空画布内容（切会话或离线时调用）。 */
  clear(): void;
  /** 释放 GL 纹理/着色器/监听句柄，组件卸载时调用。 */
  dispose(): void;
}

/** 全屏四边形顶点着色器（NDC 坐标 + 对应纹理坐标）。 */
const VERTEX_SHADER_SOURCE = `
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_uv = a_uv;
}
`;

/** 全屏纹理采样片元着色器。 */
const FRAGMENT_SHADER_SOURCE = `
precision mediump float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  gl_FragColor = texture2D(u_tex, v_uv);
}
`;

/** 全屏 TRIANGLE_STRIP 顶点数据：[x, y, u, v] × 4 顶点。 */
const FULLSCREEN_QUAD_VERTICES = new Float32Array([
  -1, -1, 0, 0,
  1, -1, 1, 0,
  -1, 1, 0, 1,
  1, 1, 1, 1,
]);

/** 单个顶点占用的浮点数个数（2 个位置分量 + 2 个 UV 分量）。 */
const FLOATS_PER_VERTEX = 4;

/** 单个 32 位浮点数的字节数。 */
const BYTES_PER_FLOAT = 4;

/** 顶点步长（字节）。 */
const VERTEX_STRIDE_BYTES = FLOATS_PER_VERTEX * BYTES_PER_FLOAT;

/** UV 属性在顶点缓冲中的字节偏移。 */
const UV_OFFSET_BYTES = 2 * BYTES_PER_FLOAT;

/** 全屏四边形顶点总数（TRIANGLE_STRIP 4 个顶点）。 */
const QUAD_VERTEX_COUNT = 4;

/** 编译单个 GLSL 着色器；失败返回 null 并释放句柄。 */
function compileShader(
  gl: WebGLRenderingContext,
  type: number,
  source: string,
): WebGLShader | null {
  const shader = gl.createShader(type);
  if (!shader) return null;
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    gl.deleteShader(shader);
    return null;
  }
  return shader;
}

/** 链接 WebGL 着色器程序并初始化全屏四边形几何与动态纹理。 */
interface GlResources {
  program: WebGLProgram;
  buffer: WebGLBuffer;
  texture: WebGLTexture;
}

function initGlResources(gl: WebGLRenderingContext): GlResources | null {
  const vertexShader = compileShader(gl, gl.VERTEX_SHADER, VERTEX_SHADER_SOURCE);
  const fragmentShader = compileShader(gl, gl.FRAGMENT_SHADER, FRAGMENT_SHADER_SOURCE);
  if (!vertexShader || !fragmentShader) {
    if (vertexShader) gl.deleteShader(vertexShader);
    if (fragmentShader) gl.deleteShader(fragmentShader);
    return null;
  }

  const program = gl.createProgram();
  if (!program) {
    gl.deleteShader(vertexShader);
    gl.deleteShader(fragmentShader);
    return null;
  }
  gl.attachShader(program, vertexShader);
  gl.attachShader(program, fragmentShader);
  gl.linkProgram(program);
  // 链接完成后即可删除中间 shader 对象。
  gl.deleteShader(vertexShader);
  gl.deleteShader(fragmentShader);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    gl.deleteProgram(program);
    return null;
  }

  const buffer = gl.createBuffer();
  const texture = gl.createTexture();
  if (!buffer || !texture) {
    if (buffer) gl.deleteBuffer(buffer);
    if (texture) gl.deleteTexture(texture);
    gl.deleteProgram(program);
    return null;
  }

  gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  gl.bufferData(gl.ARRAY_BUFFER, FULLSCREEN_QUAD_VERTICES, gl.STATIC_DRAW);

  const posLoc = gl.getAttribLocation(program, "a_pos");
  const uvLoc = gl.getAttribLocation(program, "a_uv");
  if (posLoc < 0 || uvLoc < 0) {
    gl.deleteBuffer(buffer);
    gl.deleteTexture(texture);
    gl.deleteProgram(program);
    return null;
  }
  gl.enableVertexAttribArray(posLoc);
  gl.vertexAttribPointer(posLoc, 2, gl.FLOAT, false, VERTEX_STRIDE_BYTES, 0);
  gl.enableVertexAttribArray(uvLoc);
  gl.vertexAttribPointer(uvLoc, 2, gl.FLOAT, false, VERTEX_STRIDE_BYTES, UV_OFFSET_BYTES);

  gl.activeTexture(gl.TEXTURE0);
  gl.bindTexture(gl.TEXTURE_2D, texture);
  // 非 2 的幂分辨率（如 1920x1080）必须用 CLAMP_TO_EDGE + LINEAR 才能在 WebGL1/2 正常采样。
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  // VideoFrame 原点在左上角，WebGL 纹理原点在左下角，上传时翻转 Y 轴对齐屏幕方向。
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, 1);

  const texLoc = gl.getUniformLocation(program, "u_tex");
  if (texLoc) {
    gl.uniform1i(texLoc, 0);
  }
  gl.clearColor(0, 0, 0, 1);

  return { program, buffer, texture };
}

/** 构造 WebGL2 / WebGL1 纹理直绘渲染器；初始化失败返回 null。 */
function tryCreateWebglRenderer(
  canvas: HTMLCanvasElement,
  kind: "webgl2" | "webgl",
): ScreenCanvasRenderer | null {
  const attrs: WebGLContextAttributes = {
    alpha: false,
    antialias: false,
    depth: false,
    stencil: false,
    desynchronized: true,
    powerPreference: "high-performance",
    preserveDrawingBuffer: false,
  };
  let gl: WebGLRenderingContext | null = null;
  try {
    gl = canvas.getContext(kind, attrs) as WebGLRenderingContext | null;
  } catch {
    return null;
  }
  if (!gl) return null;

  let resources = initGlResources(gl);
  if (!resources) return null;

  let contextLost = false;
  let lastViewportWidth = 0;
  let lastViewportHeight = 0;

  const handleContextLost = (event: Event) => {
    event.preventDefault();
    contextLost = true;
    resources = null;
  };
  const handleContextRestored = () => {
    contextLost = false;
    lastViewportWidth = 0;
    lastViewportHeight = 0;
    resources = gl ? initGlResources(gl) : null;
  };
  if (typeof canvas.addEventListener === "function") {
    canvas.addEventListener("webglcontextlost", handleContextLost);
    canvas.addEventListener("webglcontextrestored", handleContextRestored);
  }

  return {
    backend: kind,
    draw(frame: VideoFrame) {
      if (!gl || contextLost || !resources) return;
      const width = frame.displayWidth;
      const height = frame.displayHeight;
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
      if (lastViewportWidth !== width || lastViewportHeight !== height) {
        gl.viewport(0, 0, width, height);
        lastViewportWidth = width;
        lastViewportHeight = height;
      }
      gl.bindTexture(gl.TEXTURE_2D, resources.texture);
      // VideoFrame 经 WebGL texImage2D 直传显存纹理（类型声明里未纳入 TexImageSource，按标准运行时支持强转）。
      gl.texImage2D(
        gl.TEXTURE_2D,
        0,
        gl.RGBA,
        gl.RGBA,
        gl.UNSIGNED_BYTE,
        frame as unknown as TexImageSource,
      );
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, QUAD_VERTEX_COUNT);
    },
    clear() {
      if (!gl || contextLost) return;
      gl.clear(gl.COLOR_BUFFER_BIT);
    },
    dispose() {
      if (typeof canvas.removeEventListener === "function") {
        canvas.removeEventListener("webglcontextlost", handleContextLost);
        canvas.removeEventListener("webglcontextrestored", handleContextRestored);
      }
      if (gl && resources && !contextLost) {
        gl.deleteTexture(resources.texture);
        gl.deleteBuffer(resources.buffer);
        gl.deleteProgram(resources.program);
      }
      resources = null;
      gl = null;
    },
  };
}

/** 构造 Canvas 2D 回退渲染器（关闭 alpha 并启用 desynchronized 降低合成延迟）。 */
function tryCreateCanvas2dRenderer(canvas: HTMLCanvasElement): ScreenCanvasRenderer | null {
  const ctx = canvas.getContext("2d", { alpha: false, desynchronized: true });
  if (!ctx) return null;
  return {
    backend: "2d",
    draw(frame: VideoFrame) {
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
      }
      ctx.drawImage(frame as unknown as CanvasImageSource, 0, 0);
    },
    clear() {
      ctx.clearRect(0, 0, canvas.width, canvas.height);
    },
    dispose() {
      // Canvas 2D 上下文由画布生命周期托管，无需手动释放对象。
    },
  };
}

/**
 * 为指定画布创建最佳可用渲染器：WebGL2 → WebGL1 → Canvas 2D。
 *
 * 注意：同一个 `<canvas>` 元素一旦成功获取一种上下文就无法再改换另一种，
 * 因此按优先级逐个探测，首个初始化成功者即为本画布的持久渲染器。
 */
export function createScreenCanvasRenderer(canvas: HTMLCanvasElement): ScreenCanvasRenderer | null {
  return (
    tryCreateWebglRenderer(canvas, "webgl2") ??
    tryCreateWebglRenderer(canvas, "webgl") ??
    tryCreateCanvas2dRenderer(canvas)
  );
}
