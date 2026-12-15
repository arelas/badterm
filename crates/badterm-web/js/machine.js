// The WebAssembly module, wrapped: one of these is one call (or, in
// decoder.js, one decoder). See src/ffi.rs for the other side.

import { Files, Wasi } from './wasi.js';

/** Fetch and compile badterm.wasm. */
export async function load(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`badterm.wasm: ${response.status} ${response.statusText}`);
  // Streaming needs the server to call it application/wasm; not all do.
  if (/^application\/wasm\b/.test(response.headers.get('content-type') ?? '')) {
    return WebAssembly.compileStreaming(response);
  }
  return WebAssembly.compile(await response.arrayBuffer());
}

export class Machine {
  static async start(module, files = new Files()) {
    const wasi = new Wasi(files);
    const { exports } = await WebAssembly.instantiate(module, wasi.imports);
    wasi.memory = exports.memory;
    exports._initialize();
    return new Machine(exports, files);
  }

  constructor(exports, files) {
    this.x = exports;
    this.files = files;
  }

  /** Put bytes (or text) where the module looks for them; their length. */
  put(data) {
    const bytes = typeof data === 'string' ? new TextEncoder().encode(data) : data;
    const at = this.x.bt_input(bytes.length);
    new Uint8Array(this.x.memory.buffer, at, bytes.length).set(bytes);
    return bytes.length;
  }

  /** A copy of the `len` bytes the module left. */
  result(len) {
    return new Uint8Array(this.x.memory.buffer, this.x.bt_result(), len).slice();
  }

  begin(options) {
    if (!this.x.bt_new(this.put(JSON.stringify(options)))) throw new Error('bad options');
  }

  receive(bytes) {
    this.x.bt_receive(this.put(bytes));
  }

  show(bytes) {
    this.x.bt_show(this.put(bytes));
  }

  key(name, mods) {
    return this.x.bt_key(this.put(name), mods) !== 0;
  }

  type(text) {
    this.x.bt_type(this.put(text));
  }

  paste(text) {
    this.x.bt_paste(this.put(text));
  }

  upload(paths) {
    this.x.bt_upload(this.put(JSON.stringify(paths)));
  }

  /** What to send the BBS, or null. */
  output() {
    const n = this.x.bt_output();
    return n ? this.result(n) : null;
  }

  events() {
    const n = this.x.bt_events();
    return n ? JSON.parse(new TextDecoder().decode(this.result(n))) : [];
  }

  text() {
    return new TextDecoder().decode(this.result(this.x.bt_screen_text()));
  }

  /** Draw if anything changed: the frame (a view, not a copy), or null. */
  draw() {
    if (!this.x.bt_draw()) return null;
    return this.frame();
  }

  frame() {
    const [width, height] = [this.x.bt_width(), this.x.bt_height()];
    const pixels = new Uint8Array(this.x.memory.buffer, this.x.bt_pixels(), width * height * 4);
    return { width, height, pixels };
  }

  /** `frames` of interleaved stereo, copied out. */
  mix(frames) {
    const at = this.x.bt_mix(frames);
    return new Float32Array(this.x.memory.buffer, at, frames * 2).slice();
  }

  /** A sound file waiting to be decoded: { id, data }, or null. */
  undecoded() {
    const id = this.x.bt_undecoded();
    return id ? { id, data: this.result(this.x.bt_result_len()) } : null;
  }

  /** Give sound `id` its samples (an Int16Array). */
  decoded(id, pcm) {
    this.x.bt_decoded(id, this.put(new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength)));
  }

  /** Decode a sound file: an Int16Array, empty if it can't be. */
  decode(data) {
    const n = this.x.bt_decode(this.put(data));
    return new Int16Array(this.x.memory.buffer, this.x.bt_pcm(), n).slice();
  }
}
