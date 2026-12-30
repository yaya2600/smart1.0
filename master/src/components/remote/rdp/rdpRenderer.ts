/**
 * RDP 帧渲染器：把后端推来的脏矩形画上画布。
 *
 * 首选 WebGL2：整屏纹理常驻显存，局部矩形走 `texSubImage2D`，GPU 负责缩放，
 * 1080p 下一帧只上传真正变化的像素，不再整屏重画。
 * 环境拿不到 WebGL2 时退回 2D 离屏画布 + drawImage，行为一致、只是每次多一次拷贝。
 *
 * 坐标系：RDP 像素是「左上角原点、行优先」；顶点 UV 把上边映射到 v=0，
 * 所以纹理不用翻转，直接按内存顺序上传即可正常显示。
 */

import { RECT_FORMAT_RGBA, type FrameUpdate, type RectPayload } from "./frameProtocol";

/** 每像素字节数（RGBA8888）；长度校验用。 */
const BYTES_PER_PIXEL = 4;
/** 取不到 devicePixelRatio 时的兜底值：1 表示一个 CSS 像素对应一个画布像素。 */
const FALLBACK_DEVICE_PIXEL_RATIO = 1;
/** 顶点属性步长：每顶点 4 个 float（x、y、u、v）。 */
const VERTEX_STRIDE_BYTES = 16;
/** UV 在顶点里的字节偏移：前两个 float 是位置。 */
const UV_OFFSET_BYTES = 8;

/**
 * WebGL 上下文属性。
 * 不要 alpha / 深度 / 模板，画面是不透明位图；`desynchronized` 降低合成延迟。
 * 开启 `preserveDrawingBuffer` 让会话缩略图可以在任意时刻从画布取帧（否则合帧后读回为空白）。
 */
const GL_CONTEXT_ATTRIBUTES: WebGLContextAttributes = {
  alpha: false,
  antialias: false,
  depth: false,
  stencil: false,
  premultipliedAlpha: false,
  preserveDrawingBuffer: true,
  desynchronized: true,
};

/**
 * 覆盖整屏的两个三角形（TRIANGLE_STRIP）。
 * 每行 `x y u v`：左下、右下、左上、右上；上边取 v=0 对应纹理第 0 行。
 */
const QUAD_VERTICES = new Float32Array([
  -1, -1, 0, 1,
  1, -1, 1, 1,
  -1, 1, 0, 0,
  1, 1, 1, 0,
]);

const VERTEX_SHADER = `#version 300 es
in vec2 a_pos;
in vec2 a_uv;
out vec2 v_uv;
void main() {
  v_uv = a_uv;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}`;

const FRAGMENT_SHADER = `#version 300 es
precision mediump float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 outColor;
void main() {
  outColor = texture(u_tex, v_uv);
}`;

/** 帧渲染器：画布尺寸由 `resize` 决定，像素由 `draw` 更新。 */
export interface RdpFrameSink {
  /** 设置画布 CSS 尺寸（内部按 devicePixelRatio 换算后备缓冲）。 */
  resize(cssWidth: number, cssHeight: number): void;
  /** 上传一帧的脏矩形并重绘。 */
  draw(update: FrameUpdate): void;
  /** 释放 GL 资源与事件监听；画布本身留给 React 卸载。 */
  dispose(): void;
}

/** 编译单个着色器；失败时抛错，由工厂回落 2D。 */
function compileShader(gl: WebGL2RenderingContext, type: number, source: string): WebGLShader {
  const shader = gl.createShader(type);
  if (shader === null) throw new Error("创建着色器失败");
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const log = gl.getShaderInfoLog(shader) ?? "未知编译错误";
    gl.deleteShader(shader);
    throw new Error(`着色器编译失败：${log}`);
  }
  return shader;
}

/** 链接顶点/片元着色器；失败时抛错。 */
function linkProgram(gl: WebGL2RenderingContext): WebGLProgram {
  const vertex = compileShader(gl, gl.VERTEX_SHADER, VERTEX_SHADER);
  const fragment = compileShader(gl, gl.FRAGMENT_SHADER, FRAGMENT_SHADER);
  const program = gl.createProgram();
  if (program === null) throw new Error("创建着色器程序失败");
  gl.attachShader(program, vertex);
  gl.attachShader(program, fragment);
  gl.linkProgram(program);
  // 链接完成后着色器对象就能删，程序会自己持有编译产物。
  gl.deleteShader(vertex);
  gl.deleteShader(fragment);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    const log = gl.getProgramInfoLog(program) ?? "未知链接错误";
    gl.deleteProgram(program);
    throw new Error(`着色器链接失败：${log}`);
  }
  return program;
}

/** WebGL2 渲染器。 */
class GlFrameSink implements RdpFrameSink {
  private readonly canvas: HTMLCanvasElement;
  private readonly gl: WebGL2RenderingContext;
  private readonly handleContextLost: (event: Event) => void;
  private readonly handleContextRestored: () => void;

  private program: WebGLProgram | null = null;
  private buffer: WebGLBuffer | null = null;
  private texture: WebGLTexture | null = null;
  private texWidth = 0;
  private texHeight = 0;
  private lost = false;
  private warnedFormat = false;
  private disposed = false;

  constructor(canvas: HTMLCanvasElement, gl: WebGL2RenderingContext) {
    this.canvas = canvas;
    this.gl = gl;
    this.handleContextLost = (event: Event) => {
      // preventDefault 是恢复上下文的前提；不拦下来就再也不会触发 restored。
      event.preventDefault();
      this.lost = true;
      this.texture = null;
      this.texWidth = 0;
      this.texHeight = 0;
    };
    this.handleContextRestored = () => {
      this.lost = false;
      // 上下文恢复后所有 GL 对象都已失效，重新建一遍。
      try {
        this.initResources();
      } catch (error: unknown) {
        console.warn("RDP 画面上下文恢复失败：", error);
        this.lost = true;
      }
    };
    // W12：先完成 GL 资源初始化再绑定上下文监听；失败时立即清理半成品对象，避免泄漏监听与 Program。
    this.initResources();
    canvas.addEventListener("webglcontextlost", this.handleContextLost);
    canvas.addEventListener("webglcontextrestored", this.handleContextRestored);
  }

  /** 建程序、顶点缓冲和采样器状态；构造与上下文恢复共用。 */
  private initResources(): void {
    const gl = this.gl;
    const program = linkProgram(gl);
    let buffer: WebGLBuffer | null = null;
    try {
      gl.useProgram(program);
      buffer = gl.createBuffer();
      if (buffer === null) throw new Error("创建顶点缓冲失败");
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.bufferData(gl.ARRAY_BUFFER, QUAD_VERTICES, gl.STATIC_DRAW);

      const positionLocation = gl.getAttribLocation(program, "a_pos");
      const uvLocation = gl.getAttribLocation(program, "a_uv");
      if (positionLocation < 0 || uvLocation < 0) throw new Error("顶点属性缺失");
      gl.enableVertexAttribArray(positionLocation);
      gl.vertexAttribPointer(positionLocation, 2, gl.FLOAT, false, VERTEX_STRIDE_BYTES, 0);
      gl.enableVertexAttribArray(uvLocation);
      gl.vertexAttribPointer(uvLocation, 2, gl.FLOAT, false, VERTEX_STRIDE_BYTES, UV_OFFSET_BYTES);

      const sampler = gl.getUniformLocation(program, "u_tex");
      gl.uniform1i(sampler, 0);

      // 纹理按紧凑 RGBA 解释：不解包对齐假设、不翻转、不预乘。
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
      gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, false);

      this.program = program;
      this.buffer = buffer;
    } catch (error) {
      if (buffer !== null) gl.deleteBuffer(buffer);
      gl.deleteProgram(program);
      throw error;
    }
  }

  resize(cssWidth: number, cssHeight: number): void {
    if (this.disposed) return;
    const dpr = window.devicePixelRatio || FALLBACK_DEVICE_PIXEL_RATIO;
    const pixelWidth = Math.max(1, Math.round(cssWidth * dpr));
    const pixelHeight = Math.max(1, Math.round(cssHeight * dpr));
    this.canvas.style.width = `${cssWidth}px`;
    this.canvas.style.height = `${cssHeight}px`;
    if (this.canvas.width !== pixelWidth || this.canvas.height !== pixelHeight) {
      // 改后备缓冲会清屏并重置 viewport，所以改完必须重画一次。
      this.canvas.width = pixelWidth;
      this.canvas.height = pixelHeight;
    }
    this.present();
  }

  draw(update: FrameUpdate): void {
    if (this.disposed || this.lost || update.rects.length === 0) return;
    if (this.texture === null || this.texWidth !== update.width || this.texHeight !== update.height) {
      this.createTexture(update.width, update.height);
    }
    const texture = this.texture;
    if (texture === null) return;
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, texture);
    for (const rect of update.rects) {
      this.uploadRect(rect);
    }
    this.present();
  }

  /** 建一张空纹理并接受后续局部更新。 */
  private createTexture(width: number, height: number): void {
    const gl = this.gl;
    if (this.texture !== null) gl.deleteTexture(this.texture);
    const texture = gl.createTexture();
    if (texture === null) return;
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    // 先分配存储，之后整屏首帧也走 texSubImage2D，路径只有一条。
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    this.texture = texture;
    this.texWidth = width;
    this.texHeight = height;
  }

  /** 上传一块矩形；格式不是 RGBA 或长度不符就跳过，不让一帧坏数据打断渲染。 */
  private uploadRect(rect: RectPayload): void {
    if (rect.format !== RECT_FORMAT_RGBA) {
      if (!this.warnedFormat) {
        this.warnedFormat = true;
        console.warn(`RDP 画面收到暂不支持的矩形格式 ${rect.format}，已跳过`);
      }
      return;
    }
    if (rect.payload.byteLength !== rect.w * rect.h * BYTES_PER_PIXEL) return;
    const gl = this.gl;
    gl.texSubImage2D(
      gl.TEXTURE_2D,
      0,
      rect.x,
      rect.y,
      rect.w,
      rect.h,
      gl.RGBA,
      gl.UNSIGNED_BYTE,
      rect.payload,
    );
  }

  /** 按当前画布尺寸整屏重画；窗口缩放后靠它把已有纹理重新铺满。 */
  private present(): void {
    const texture = this.texture;
    if (this.lost || texture === null || this.program === null) return;
    const { canvas, gl } = this;
    if (canvas.width === 0 || canvas.height === 0) return;
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.useProgram(this.program);
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    const gl = this.gl;
    if (this.texture !== null) gl.deleteTexture(this.texture);
    if (this.buffer !== null) gl.deleteBuffer(this.buffer);
    if (this.program !== null) gl.deleteProgram(this.program);
    this.texture = null;
    this.buffer = null;
    this.program = null;
    this.canvas.removeEventListener("webglcontextlost", this.handleContextLost);
    this.canvas.removeEventListener("webglcontextrestored", this.handleContextRestored);
  }
}

/** 2D 兜底渲染器：离屏画布保留整屏像素，脏矩形写进离屏，再等比铺满。 */
class FlatFrameSink implements RdpFrameSink {
  private readonly canvas: HTMLCanvasElement;
  private readonly context: CanvasRenderingContext2D | null;
  private readonly buffer: HTMLCanvasElement;
  private warnedFormat = false;
  private disposed = false;

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    this.context = canvas.getContext("2d");
    this.buffer = document.createElement("canvas");
  }

  resize(cssWidth: number, cssHeight: number): void {
    if (this.disposed) return;
    const dpr = window.devicePixelRatio || FALLBACK_DEVICE_PIXEL_RATIO;
    const pixelWidth = Math.max(1, Math.round(cssWidth * dpr));
    const pixelHeight = Math.max(1, Math.round(cssHeight * dpr));
    this.canvas.style.width = `${cssWidth}px`;
    this.canvas.style.height = `${cssHeight}px`;
    if (this.canvas.width !== pixelWidth || this.canvas.height !== pixelHeight) {
      this.canvas.width = pixelWidth;
      this.canvas.height = pixelHeight;
    }
    this.present();
  }

  draw(update: FrameUpdate): void {
    if (this.disposed || update.rects.length === 0) return;
    if (this.buffer.width !== update.width || this.buffer.height !== update.height) {
      this.buffer.width = update.width;
      this.buffer.height = update.height;
    }
    const bufferContext = this.buffer.getContext("2d");
    if (bufferContext === null) return;
    for (const rect of update.rects) {
      if (rect.format !== RECT_FORMAT_RGBA) {
        if (!this.warnedFormat) {
          this.warnedFormat = true;
          console.warn(`RDP 画面收到暂不支持的矩形格式 ${rect.format}，已跳过`);
        }
        continue;
      }
      if (rect.w === 0 || rect.h === 0) continue;
      if (rect.payload.byteLength !== rect.w * rect.h * BYTES_PER_PIXEL) continue;
      // 2D 路径必须按行拷进 ImageData，WebGL 的零拷贝视图在这里用不上。
      const pixels = new Uint8ClampedArray(rect.payload);
      bufferContext.putImageData(new ImageData(pixels, rect.w, rect.h), rect.x, rect.y);
    }
    this.present();
  }

  private present(): void {
    const context = this.context;
    if (this.disposed || context === null) return;
    context.clearRect(0, 0, this.canvas.width, this.canvas.height);
    if (this.buffer.width === 0 || this.buffer.height === 0) return;
    context.drawImage(this.buffer, 0, 0, this.canvas.width, this.canvas.height);
  }

  dispose(): void {
    this.disposed = true;
  }
}

/**
 * 按环境挑渲染器：优先 WebGL2，失败回落 2D。
 * 同一块画布只能取到一种上下文，所以 WebGL2 取到后初始化失败也不会再降级，
 * 此时 2D 上下文为 null，画面停住但输入与光标逻辑不受影响。
 */
export function createRdpFrameSink(canvas: HTMLCanvasElement): RdpFrameSink {
  const gl = canvas.getContext("webgl2", GL_CONTEXT_ATTRIBUTES);
  if (gl !== null) {
    try {
      return new GlFrameSink(canvas, gl);
    } catch (error: unknown) {
      console.warn("RDP WebGL 渲染器初始化失败：", error);
    }
  }
  return new FlatFrameSink(canvas);
}