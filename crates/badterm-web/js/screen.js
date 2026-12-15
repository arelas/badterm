// The frame the terminal drew, scaled onto the canvas. Pixels stay sharp at
// any size: only the seams between them, where a screen pixel straddles
// two of the frame's, are blended (as the desktop app's fullscreen does).

const VERTEX = `#version 300 es
void main() {
  vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1);
  gl_Position = vec4(p * 4.0 - 1.0, 0.0, 1.0);
}`;

// The frame's bytes are B, G, R, unused: hence the .bgr.
const FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D frame;
uniform vec2 size;
uniform vec4 rect;
out vec4 color;
void main() {
  vec2 at = vec2(gl_FragCoord.x - rect.x, rect.y + rect.w - gl_FragCoord.y) - vec2(0.5, 0.5);
  vec2 step_ = size / rect.zw;
  vec2 lo = at * step_, hi = lo + step_;
  if (step_.x > 1.0 || step_.y > 1.0) {
    vec3 sum = vec3(0.0);
    for (int i = 0; i < 16; i++) {
      vec2 f = (vec2(i & 3, i >> 2) + 0.5) / 4.0;
      sum += texture(frame, mix(lo, hi, f) / size).bgr;
    }
    color = vec4(sum / 16.0, 1.0);
    return;
  }
  vec2 seam = floor(hi + 1e-4);
  vec2 share = clamp((seam - lo) / step_, 0.0, 1.0);
  color = vec4(texture(frame, (seam + 0.5 - share) / size).bgr, 1.0);
}`;

export class Screen {
  constructor(canvas) {
    this.canvas = canvas;
    this.rect = [0, 0, 1, 1];
    this.frame = [0, 0];
    /** "fill" (as large as fits), or "integer" (whole multiples only). */
    this.scaling = 'fill';
    /** The picture's shape, or 0 for square pixels. */
    this.aspect = 0;
    this.gl = canvas.getContext('webgl2', { alpha: false, antialias: false, depth: false });
    if (this.gl) {
      this.start();
      canvas.addEventListener('webglcontextlost', (e) => e.preventDefault());
      canvas.addEventListener('webglcontextrestored', () => this.start());
    } else {
      this.flat = canvas.getContext('2d', { alpha: false });
    }
  }

  start() {
    const gl = this.gl;
    const program = gl.createProgram();
    for (const [type, source] of [
      [gl.VERTEX_SHADER, VERTEX],
      [gl.FRAGMENT_SHADER, FRAGMENT],
    ]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS) && !gl.isContextLost()) {
      throw new Error(`the screen's shader: ${gl.getProgramInfoLog(program)}`);
    }
    gl.useProgram(program);
    gl.bindVertexArray(gl.createVertexArray());
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const [name, value] of [
      [gl.TEXTURE_MIN_FILTER, gl.LINEAR],
      [gl.TEXTURE_MAG_FILTER, gl.LINEAR],
      [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE],
      [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
    ]) {
      gl.texParameteri(gl.TEXTURE_2D, name, value);
    }
    this.at = { size: gl.getUniformLocation(program, 'size'), rect: gl.getUniformLocation(program, 'rect') };
    this.frame = [0, 0];
  }

  /** Where a `w` x `h` frame goes on the canvas: [x, y, width, height]. */
  place(w, h) {
    const [cw, ch] = [this.canvas.width, this.canvas.height];
    const tall = this.aspect ? w / this.aspect : h;
    let scale = Math.min(cw / w, ch / tall);
    if (this.scaling === 'integer' && scale >= 1) scale = Math.floor(scale);
    const [dw, dh] = [Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(tall * scale))];
    return [(cw - dw) >> 1, (ch - dh) >> 1, dw, dh];
  }

  draw({ width, height, pixels }) {
    this.rect = this.place(width, height);
    if (!this.gl) return this.drawFlat(width, height, pixels);
    const gl = this.gl;
    const [x, y, w, h] = this.rect;
    if (this.frame[0] !== width || this.frame[1] !== height) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
      this.frame = [width, height];
    } else {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    }
    gl.disable(gl.SCISSOR_TEST);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    // (WebGL counts from the bottom.)
    const bottom = this.canvas.height - y - h;
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.enable(gl.SCISSOR_TEST);
    gl.scissor(x, bottom, w, h);
    gl.uniform2f(this.at.size, width, height);
    gl.uniform4f(this.at.rect, x, bottom, w, h);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  /** Without WebGL: the browser's own scaling. */
  drawFlat(width, height, pixels) {
    if (!this.copy || this.copy.width !== width || this.copy.height !== height) {
      this.copy = new OffscreenCanvas(width, height);
    }
    const image = new ImageData(width, height);
    const to = new Uint32Array(image.data.buffer);
    const from = new Uint32Array(pixels.buffer, pixels.byteOffset, width * height);
    for (let i = 0; i < to.length; i++) {
      const p = from[i];
      to[i] = 0xff000000 | ((p & 0xff) << 16) | (p & 0xff00) | ((p >> 16) & 0xff);
    }
    this.copy.getContext('2d').putImageData(image, 0, 0);
    const [x, y, w, h] = this.rect;
    this.flat.fillRect(0, 0, this.canvas.width, this.canvas.height);
    this.flat.imageSmoothingEnabled = w < width || h < height || w % width !== 0 || h % height !== 0;
    this.flat.drawImage(this.copy, x, y, w, h);
  }

  /** A point of the canvas as [x, y], 0 to 1 across the picture. */
  point(x, y) {
    const [rx, ry, w, h] = this.rect;
    return [(x - rx) / w, (y - ry) / h];
  }
}
