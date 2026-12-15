// One terminal, off the page's main thread: the call (a WebSocket), the
// WebAssembly module, the canvas and the mixing. Whatever the page is
// doing, the picture keeps its frame rate and the music keeps time.
//
// badterm.js sends { do: name, ... }; see `actions` for what there is. It
// gets back { type: name, ... }.

import { Cache } from './cache.js';
import { load, Machine } from './machine.js';
import { Screen } from './screen.js';
import { Files } from './wasi.js';

/** Frames of sound mixed at a time (12 ms). */
const CHUNK = 512;
/** How far ahead to mix: from 58 ms, more if that proves too little. */
const AHEAD = 2560;
const AHEAD_MAX = 12288;

let module; // the compiled badterm.wasm (a promise)
let machine; // the call on screen
let screen;
let decoder; // a promise of the decoding worker
let socket;
let calls = 0;
let frameAsked = false;
let timer;
let speaker;
let live = false; // the sound is being heard
let tracking = false; // the BBS wants the mouse
let ahead = 0;
let target = AHEAD;
let skippedAt = performance.now();
const stats = { frames: 0, drawMs: 0, drawMaxMs: 0, underruns: 0, received: 0, decoded: 0 };

const say = (type, more = {}, transfer = []) => postMessage({ type, ...more }, transfer);

/** Run `work` on the call; if the module fails, the call is over. */
function use(work) {
  if (!machine) return undefined;
  try {
    return work(machine);
  } catch (e) {
    console.error('badterm:', e);
    machine = null;
    speaker?.postMessage(null);
    const s = socket;
    socket = null;
    s?.close();
    say('closed', { error: 'BadTerm ran into a problem and stopped.' });
    return undefined;
  }
}

/** Send what there is to send, pass events on, keep the sound going. */
function flush(m) {
  const out = m.output();
  if (out && socket?.readyState === WebSocket.OPEN) socket.send(out);
  for (const e of m.events()) event(m, e);
  for (let s; (s = m.undecoded()); ) decode(m, s);
  mix(m);
  const now = m.x.bt_tracking() !== 0;
  if (now !== tracking) say('mouse', { on: (tracking = now) });
}

/** After anything that may have changed something: pass it all on, and
 *  draw at the next frame. */
function settle() {
  use((m) => {
    flush(m);
    clearTimeout(timer);
    timer = setTimeout(tick, Math.max(1, m.x.bt_next_due()));
  });
  if (!frameAsked) {
    frameAsked = true;
    requestFrame(draw);
  }
}

const requestFrame = globalThis.requestAnimationFrame?.bind(globalThis) ?? ((f) => setTimeout(f, 16));

/** What time brings, without a frame being due: the page may be hidden,
 *  and then there are no frames at all. */
function tick() {
  use((m) => {
    m.x.bt_poll();
    if (!live) {
      const now = performance.now();
      m.x.bt_skip(Math.min(2000, now - skippedAt));
      skippedAt = now;
    }
  });
  settle();
}

function draw() {
  frameAsked = false;
  const began = performance.now();
  const frame = use((m) => {
    m.x.bt_poll();
    flush(m);
    return m.draw();
  });
  if (!frame) return;
  size(frame);
  screen.draw(frame);
  const took = performance.now() - began;
  stats.frames++;
  stats.drawMs += took;
  stats.drawMaxMs = Math.max(stats.drawMaxMs, took);
  // Baud rate emulation and waits for sounds go on from frame to frame.
  if (use((m) => m.x.bt_next_due()) <= 16) settle();
}

let shape = '';
function size({ width, height }) {
  if (shape === `${width}x${height}`) return;
  shape = `${width}x${height}`;
  say('size', { width, height });
}

function event(m, e) {
  if (e.type === 'hangup') {
    socket?.close();
  } else if (e.type === 'done') {
    for (const path of e.files.map((f) => f.replace(/^\//, ''))) {
      const data = m.files.get(path)?.slice();
      if (data) say('file', { name: path.split('/').pop(), data }, [data.buffer]);
      m.files.remove(path);
    }
    say('done', { sending: e.sending, error: e.error, count: e.files.length });
  } else {
    say(e.type, e);
  }
}

// ---- Sound -------------------------------------------------------------------

function mix(m) {
  if (!live) return;
  while (ahead < target && m.x.bt_audible()) {
    const chunk = m.mix(CHUNK);
    speaker.postMessage(chunk, [chunk.buffer]);
    ahead += CHUNK;
  }
}

function played({ data }) {
  ahead = Math.max(0, ahead - data);
  use((m) => {
    if (ahead === 0 && m.x.bt_audible()) {
      // It ran dry with more to come: stay further ahead from now on.
      stats.underruns++;
      target = Math.min(AHEAD_MAX, target + CHUNK * 2);
    }
    mix(m);
  });
}

async function startDecoder() {
  try {
    const worker = new Worker(new URL('./decoder.js', import.meta.url), { type: 'module' });
    worker.waiting = new Map(); // sound number -> the call it is for
    worker.onmessage = ({ data: { id, pcm } }) => {
      const m = worker.waiting.get(id);
      worker.waiting.delete(id);
      stats.decoded++;
      if (m !== machine) return;
      use(() => m.decoded(id, pcm));
      settle();
    };
    worker.postMessage({ module: await module });
    return worker;
  } catch {
    return null;
  }
}

async function decode(m, { id, data }) {
  decoder ??= startDecoder();
  const worker = await decoder;
  if (worker) {
    worker.waiting.set(id, m);
    worker.postMessage({ id, data }, [data.buffer]);
  } else if (m === machine) {
    // No workers inside workers here: it costs a frame or two instead.
    use(() => m.decoded(id, m.decode(data)));
  }
}

// ---- The call ------------------------------------------------------------------

/** A fresh module for a new screen: nothing of the last call stays. */
async function begin(options, cached) {
  const files = new Files();
  if (cached) await (await Cache.open(`${options.host}_${options.port}`)).attach(files);
  const m = await Machine.start(await module, files);
  m.begin(options);
  // Sounds the last call was waiting for are nobody's now.
  decoder?.then((worker) => worker?.terminate());
  decoder = null;
  speaker?.postMessage(null);
  ahead = 0;
  return m;
}

function hangUp() {
  const s = socket;
  socket = null;
  if (s) {
    s.onopen = s.onmessage = s.onclose = s.onerror = null;
    s.close();
  }
}

async function dial({ url, options }) {
  const call = ++calls;
  hangUp();
  say('calling');
  let m;
  try {
    m = await begin(options, true);
  } catch (e) {
    return say('closed', { error: `BadTerm could not start: ${e.message}` });
  }
  if (call !== calls) return;
  machine = m;
  settle();
  let opened = false;
  let s;
  try {
    s = new WebSocket(url);
  } catch (e) {
    return say('closed', { error: e.message });
  }
  socket = s;
  s.binaryType = 'arraybuffer';
  s.onopen = () => {
    opened = true;
    use((m) => m.x.bt_connected());
    say('connected');
    settle();
  };
  s.onmessage = ({ data }) => {
    const bytes = typeof data === 'string' ? Uint8Array.from(data, (c) => c.charCodeAt(0)) : new Uint8Array(data);
    stats.received += bytes.length;
    use((m) => m.receive(bytes));
    settle();
  };
  s.onclose = () => {
    socket = null;
    use((m) => m.x.bt_closed());
    speaker?.postMessage(null);
    ahead = 0;
    say('closed', { error: opened ? null : 'No answer.' });
    settle();
  };
}

const actions = {
  start({ canvas, wasm, scaling, aspect }) {
    module = load(wasm);
    module.catch((e) => say('closed', { error: `BadTerm could not load: ${e.message}` }));
    screen = new Screen(canvas);
    screen.scaling = scaling;
    screen.aspect = aspect;
  },
  resize({ width, height }) {
    screen.canvas.width = Math.max(1, width);
    screen.canvas.height = Math.max(1, height);
    // (Setting the size clears it: draw again at once, not next frame.)
    const frame = use((m) => m.frame());
    if (frame?.width) screen.draw(frame);
  },
  async show({ data, options }) {
    const call = calls;
    const m = await begin(options, false);
    if (call !== calls) return;
    machine = m;
    use((m) => m.show(data));
    settle();
  },
  dial,
  hangup() {
    if (socket?.readyState === WebSocket.OPEN) {
      use((m) => m.x.bt_hang_up());
      return settle();
    }
    // Still dialling: the call is dropped, whatever stage it has got to.
    calls++;
    hangUp();
  },
  key({ key, mods }) {
    use((m) => m.key(key, mods));
    settle();
  },
  type({ text }) {
    use((m) => m.type(text));
    settle();
  },
  paste({ text }) {
    use((m) => m.paste(text));
    settle();
  },
  mouse({ kind, button, x, y, mods }) {
    const [fx, fy] = screen.point(x, y);
    use((m) => m.x.bt_mouse(kind, button, fx, fy, mods));
    settle();
  },
  upload({ files }) {
    use((m) => {
      const paths = files.map(({ name, data }) => {
        const path = `uploads/${name.replace(/[/\\\0]/g, '_')}`;
        m.files.put(path, data);
        return `/${path}`;
      });
      m.upload(paths);
    });
    settle();
  },
  decline() {
    use((m) => m.x.bt_decline_upload());
    settle();
  },
  cancel() {
    use((m) => m.x.bt_cancel_transfer());
    settle();
  },
  /** The speaker's port, and whether it is being heard. */
  sound({ port, on }) {
    if (port) {
      speaker = port;
      speaker.onmessage = played;
    }
    live = on && Boolean(speaker);
    skippedAt = performance.now();
    speaker?.postMessage(null);
    ahead = 0;
    if (machine) settle();
  },
  music({ on }) {
    use((m) => m.x.bt_music(on ? 1 : 0));
    settle();
  },
  /** What is on screen, and how it is going (for tests and the curious). */
  look({ id }) {
    say('look', { id, text: use((m) => m.text()) ?? '', stats: { ...stats, canvas: [screen.canvas.width, screen.canvas.height], ahead, target, live, webgl: Boolean(screen.gl) } });
  },
};

onmessage = ({ data }) => actions[data.do]?.(data);
