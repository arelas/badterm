// <badterm-terminal>: BadTerm in a web page.
//
//   <script type="module" src="/badterm/badterm.js"></script>
//   <badterm-terminal name="The Vortex" url="wss://vortexbbs.com:8811"></badterm-terminal>
//
// The terminal itself runs in a worker (worker.js); this is the part that
// must be in the page: the element, the keyboard and mouse, the sound's way
// out, files, and the little there is to press. README.md lists the
// attributes, methods and events.
//
// BadTerm is free software, GPL-3.0-or-later (see LICENSE beside this
// file). Its source: https://git.badcluster.dev/arelas/badterm

const here = (file) => new URL(file, import.meta.url);

const SHEET = `
:host {
  --accent: var(--badterm-accent, #d98e3e);
  --panel: var(--badterm-panel, #0e1015ee);
  --ink: var(--badterm-ink, #e8e6e1);
  display: grid; grid-template: minmax(0, 1fr) auto / minmax(0, 1fr); overflow: hidden; background: #000;
  font: 14px/1.4 ui-monospace, "Cascadia Mono", Menlo, Consolas, monospace;
  color: var(--ink);
}
:host([hidden]) { display: none }
:host(:fullscreen) { width: 100vw; height: 100vh }
/* As tall as the picture asks, unless the page gives the element a height. */
.screen { position: relative; overflow: hidden; aspect-ratio: var(--ratio, 640 / 400); width: 100%; height: 100% }
canvas { position: absolute; inset: 0; width: 100%; height: 100%; display: block; touch-action: manipulation; cursor: default }
textarea {
  position: absolute; left: 0; bottom: 0; width: 1px; height: 1px; padding: 0; border: 0; margin: 0;
  opacity: 0; resize: none; pointer-events: none; font-size: 16px;
}
.focus { position: absolute; inset: 0; pointer-events: none; box-shadow: inset 0 0 0 2px var(--accent); opacity: 0 }
textarea:focus-visible ~ .focus { opacity: .5 }
.on textarea:focus-visible ~ .focus { opacity: 0 }
.panel {
  position: absolute; left: 50%; bottom: 7%; transform: translateX(-50%); max-width: 88%; box-sizing: border-box;
  display: flex; flex-wrap: wrap; gap: 10px 14px; align-items: center; justify-content: center;
  padding: 12px 16px; background: var(--panel); border: 1px solid #ffffff26; border-radius: 4px;
}
.panel:empty, .bar:empty, [hidden] { display: none !important }
.panel span { overflow-wrap: anywhere }
button, .save {
  font: inherit; color: var(--ink); background: #ffffff14; border: 1px solid #ffffff30; border-radius: 3px;
  padding: 7px 14px; cursor: pointer; text-decoration: none; touch-action: manipulation;
}
button:hover, .save:hover { background: #ffffff28 }
button:focus-visible, .save:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px }
button.main { background: var(--accent); border-color: transparent; color: #14100a; font-weight: 700 }
button.main:hover { filter: brightness(1.12) }
.foot { display: flex; align-items: center; gap: 8px; padding: 4px; background: var(--badterm-strip, #0e1015) }
.state { flex: 1; padding-left: 6px; font-size: 12px; opacity: .7; white-space: nowrap; overflow: hidden; text-overflow: ellipsis }
.bar { display: flex; gap: 4px }
.bar button { padding: 5px; line-height: 0; background: none; border-color: transparent }
.bar button:hover { background: #ffffff1c }
:host(:fullscreen) .foot { display: none }
.bar svg { width: 18px; height: 18px; fill: none; stroke: currentColor; stroke-width: 1.8; stroke-linecap: round; stroke-linejoin: round }
.toast { position: absolute; left: 50%; top: 10px; transform: translateX(-50%); padding: 4px 12px; background: var(--panel); border-radius: 3px; pointer-events: none }
.keys { display: none }
@media (pointer: coarse) {
  .on ~ .foot, :host(:fullscreen) .on ~ .foot { display: flex; align-items: flex-start }
  .on ~ .foot .state { display: none }
  .on ~ .foot .keys { flex: 1; display: flex; flex-wrap: wrap; gap: 4px }
  .keys button { flex: 1; min-width: 40px; padding: 9px 4px }
  .keys button[aria-pressed=true] { background: var(--accent); color: #14100a }
  .bar button { padding: 10px 7px }
}
`;

const ICONS = {
  sound: 'M3 7v4h3l4 3.5v-11L6 7zM13 6.5a3.5 3.5 0 0 1 0 5M15 4.5a6.5 6.5 0 0 1 0 9',
  silent: 'M3 7v4h3l4 3.5v-11L6 7zM13 7l4 4M17 7l-4 4',
  full: 'M3 7V3h4M11 3h4v4M15 11v4h-4M7 15H3v-4',
  hangup: 'M9 3v6M5.5 5a6 6 0 1 0 7 0',
};

/** Named keys that go to the BBS (the rest are the browser's). */
const KEYS = new Set([
  'Enter', 'Escape', 'Backspace', 'Tab', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End',
  'PageUp', 'PageDown', 'Insert', 'Delete', 'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10',
]);
const MAC = /Mac|iPhone|iPad/.test(navigator.platform);
/** Kept in the hidden text field, so a phone's Backspace has something to
 *  delete (and so says it was pressed). */
const BLANK = '​';

const make = (tag, props = {}, ...children) => {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...children);
  return e;
};

const icon = (name) => {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 18 18');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('d', ICONS[name]);
  svg.append(path);
  return svg;
};

const amount = (n) => (n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(0)} KB` : `${(n / 1048576).toFixed(1)} MB`);

const remember = {
  get muted() {
    try {
      return localStorage.getItem('badterm-muted') === '1';
    } catch {
      return false;
    }
  },
  set muted(on) {
    try {
      localStorage.setItem('badterm-muted', on ? '1' : '0');
    } catch {
      // No storage: it lasts as long as the page.
    }
  },
};

export class BadTermTerminal extends HTMLElement {
  #worker;
  #parts;
  #online = false;
  #calling = false;
  #mouse = false;
  #muted = remember.muted;
  #audio;
  #sticky = false;
  #files = [];
  #looks = new Map();
  #observer;
  #wheel = 0;
  #splash = null;

  constructor() {
    super();
    const root = this.attachShadow({ mode: 'open', delegatesFocus: true });
    // (A constructed sheet: an inline <style> would need the page's
    // Content-Security-Policy to allow 'unsafe-inline'.)
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(SHEET);
    root.adoptedStyleSheets = [sheet];
  }

  connectedCallback() {
    if (this.#worker) return;
    // What the page set before this file had loaded.
    for (const name of ['splash', 'muted']) {
      if (!Object.hasOwn(this, name)) continue;
      const value = this[name];
      delete this[name];
      this[name] = value;
    }
    const canvas = make('canvas');
    const keys = make('textarea', { value: BLANK, spellcheck: false, autocapitalize: 'off', autocomplete: 'off' });
    keys.setAttribute('autocorrect', 'off');
    keys.setAttribute('aria-label', `${this.#name || 'BBS'} terminal`);
    const panel = make('div', { className: 'panel' });
    panel.setAttribute('role', 'status');
    const saved = make('div', { className: 'panel', hidden: true });
    const bar = make('div', { className: 'bar' });
    const toast = make('div', { className: 'toast', hidden: true });
    const row = make('div', { className: 'keys' });
    const state = make('div', { className: 'state' });
    // The controls have a strip of their own: nothing covers the BBS.
    const box = make('div', { className: 'screen' }, canvas, keys, make('div', { className: 'focus' }), panel, saved, toast);
    const foot = make('div', { className: 'foot', hidden: this.getAttribute('controls') === 'off' }, state, row, bar);
    this.#parts = { canvas, keys, panel, saved, bar, toast, row, box, state };
    this.shadowRoot.replaceChildren(box, foot);

    if (!canvas.transferControlToOffscreen || typeof WebAssembly !== 'object') {
      return this.#say('This browser is too old for BadTerm. The BBS takes calls by telnet, too.');
    }
    this.#worker = new Worker(here('./worker.js'), { type: 'module' });
    this.#worker.onmessage = ({ data }) => this.#heard(data);
    this.#worker.onerror = () => this.#say('BadTerm could not load.');
    const off = canvas.transferControlToOffscreen();
    const aspect = /^([\d.]+)[:/]([\d.]+)$/.exec(this.getAttribute('aspect') ?? '');
    if (aspect) this.style.setProperty('--ratio', `${aspect[1]} / ${aspect[2]}`);
    this.#post(
      {
        do: 'start',
        canvas: off,
        wasm: here('./badterm.wasm').href,
        scaling: this.getAttribute('scaling') ?? 'fill',
        aspect: aspect ? aspect[1] / aspect[2] : 0,
      },
      [off],
    );
    this.#observer = new ResizeObserver(([entry]) => this.#resized(entry));
    try {
      this.#observer.observe(canvas, { box: 'device-pixel-content-box' });
    } catch {
      this.#observer.observe(canvas);
    }
    this.#listen();
    this.#drawBar();
    this.#drawKeys();
    this.#ready();
    this.#showSplash();
    if (this.hasAttribute('autoconnect')) this.call();
  }

  disconnectedCallback() {
    // (Not when it is only being moved within the page.)
    queueMicrotask(() => {
      if (this.isConnected || !this.#worker) return;
      this.#worker.terminate();
      this.#worker = null;
      this.#observer.disconnect();
      this.#audio?.context.close();
      this.#audio = null;
      this.#online = this.#calling = false;
    });
  }

  // ---- For the page ---------------------------------------------------------

  /** Whether a call is on. */
  get connected() {
    return this.#online;
  }

  /** Dial. Best from a click, which is when a page may start sound. */
  call() {
    if (this.#online || this.#calling || !this.#worker) return;
    let url;
    try {
      url = this.#address();
    } catch (e) {
      return this.#say(`BadTerm has no BBS to call: ${e.message}`);
    }
    this.#calling = true;
    this.#startSound();
    this.#post({ do: 'dial', url: url.href, options: this.#options(url) });
    this.focus();
  }

  hangUp() {
    if (this.#calling) {
      this.#calling = false;
      this.#post({ do: 'hangup' });
      return this.#closed('Call cancelled.');
    }
    this.#post({ do: 'hangup' });
  }

  /** Type `text` to the BBS. */
  send(text) {
    this.#post({ do: 'type', text });
  }

  focus(options) {
    this.#parts?.keys.focus({ preventScroll: true, ...options });
  }

  get muted() {
    return this.#muted;
  }

  set muted(on) {
    this.#muted = remember.muted = Boolean(on);
    this.#level();
    this.#drawBar();
  }

  /** ANSI art to show before a call: bytes, or base64. */
  set splash(art) {
    this.#splash = typeof art === 'string' ? Uint8Array.from(atob(art), (c) => c.charCodeAt(0)) : art;
    if (this.#worker && !this.#online && !this.#calling) this.#showSplash();
  }

  async toggleFullscreen() {
    if (document.fullscreenElement === this) return document.exitFullscreen();
    try {
      await this.requestFullscreen();
    } catch {
      return this.#toast('The browser would not allow full screen');
    }
    // So that Esc and the like reach the BBS (where the browser allows it;
    // holding Esc still leaves).
    navigator.keyboard?.lock?.(['Escape', 'Tab', 'KeyW', 'KeyN', 'KeyT', 'KeyR']).catch(() => {});
    this.focus();
  }

  /** A promise of { text, stats }: the screen as text, and how it runs. */
  look() {
    return new Promise((resolve) => {
      const id = Math.random();
      this.#looks.set(id, resolve);
      this.#post({ do: 'look', id });
    });
  }

  // ---- What the attributes say ------------------------------------------------

  get #name() {
    return this.getAttribute('name') ?? '';
  }

  #number(name, otherwise) {
    const n = parseInt(this.getAttribute(name), 10);
    return Number.isFinite(n) ? n : otherwise;
  }

  /** `url`, or the page's own host with `wss-port` (or, on an http page,
   *  `ws-port`), and `host` if it is another. */
  #address() {
    const secure = location.protocol === 'https:';
    const given = this.getAttribute('url');
    if (given) {
      const url = new URL(given, location.href);
      if (/^https?:$/.test(url.protocol)) url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
      return url;
    }
    const port = this.getAttribute(secure ? 'wss-port' : 'ws-port');
    if (!port) throw new Error(`give it a url, or a ${secure ? 'wss-port' : 'ws-port'}`);
    return new URL(`${secure ? 'wss' : 'ws'}://${this.getAttribute('host') ?? location.hostname}:${port}`);
  }

  #options(url) {
    const ice = this.getAttribute('ice');
    return {
      name: this.#name,
      host: url?.hostname ?? 'web',
      port: Number(url?.port) || 0,
      telnet: this.getAttribute('protocol') !== 'raw',
      encoding: this.getAttribute('encoding') ?? 'cp437',
      cols: this.#number('cols', 80),
      rows: this.#number('rows', 25),
      font: this.#number('font', 0),
      ice: ice === null ? null : ice !== 'off',
      scrollback: this.#number('scrollback', 2000),
      music: this.getAttribute('music') ?? 'on',
      nine: this.hasAttribute('nine-dot'),
      baud: this.#number('baud', 0),
      rate: this.#audio?.context.sampleRate ?? 44100,
    };
  }

  // ---- The worker ---------------------------------------------------------------

  #post(message, transfer = []) {
    this.#worker?.postMessage(message, transfer);
  }

  #tell(name, detail) {
    this.dispatchEvent(new CustomEvent(`badterm-${name}`, { detail, bubbles: true }));
  }

  #heard(m) {
    switch (m.type) {
      case 'size':
        if (!this.hasAttribute('aspect')) this.style.setProperty('--ratio', `${m.width} / ${m.height}`);
        break;
      case 'calling':
        this.#panel('Calling…', ['Cancel', () => this.hangUp()]);
        break;
      case 'connected':
        if (!this.#calling) return;
        this.#calling = false;
        this.#online = true;
        this.#parts.box.classList.add('on');
        this.#panel('');
        this.#drawBar();
        this.#tell('connect');
        break;
      case 'closed':
        if (this.#online || this.#calling) this.#closed(m.error);
        else if (m.error) this.#say(m.error);
        break;
      case 'mouse':
        this.#mouse = m.on;
        break;
      case 'title':
        this.#tell('title', m.text);
        break;
      case 'bell':
        this.#tell('bell');
        break;
      case 'notice':
        this.#toast(m.text);
        break;
      case 'copy':
        this.#copy(m.text);
        break;
      case 'upload':
        this.#askFiles();
        break;
      case 'progress': {
        const size = m.size ? ` of ${amount(m.size)}` : '';
        const what = `${m.sending ? 'Sending' : 'Receiving'} ${m.file || '…'}: ${amount(m.bytes)}${size}`;
        this.#panel(what, ['Cancel', () => this.#post({ do: 'cancel' })]);
        break;
      }
      case 'done':
        this.#panel(this.#online ? '' : null);
        this.#toast(m.error ? `Transfer failed: ${m.error}` : m.sending ? 'Sent.' : 'Received.');
        break;
      case 'file':
        this.#received(m);
        break;
      case 'look':
        this.#looks.get(m.id)?.(m);
        this.#looks.delete(m.id);
        break;
    }
  }

  #closed(error) {
    const was = this.#online;
    this.#online = this.#calling = this.#mouse = false;
    this.#parts.box.classList.remove('on');
    this.#drawBar();
    this.#panel(error ?? 'The call has ended.', ['Call again', () => this.call(), 'main']);
    if (was) this.#tell('disconnect', error ?? null);
  }

  async #showSplash() {
    let data = this.#splash;
    const url = this.getAttribute('splash');
    if (!data && url) {
      try {
        const r = await fetch(url);
        if (r.ok) data = new Uint8Array(await r.arrayBuffer());
      } catch {
        // The page works without it.
      }
    }
    if (data && !this.#online && !this.#calling) this.#post({ do: 'show', data, options: this.#options() });
  }

  #resized(entry) {
    const device = entry.devicePixelContentBoxSize?.[0];
    const scale = devicePixelRatio;
    const width = device?.inlineSize ?? Math.round(entry.contentRect.width * scale);
    const height = device?.blockSize ?? Math.round(entry.contentRect.height * scale);
    this.#parts.scale = entry.contentRect.width ? width / entry.contentRect.width : scale;
    if (width && height) this.#post({ do: 'resize', width, height });
  }

  // ---- Sound ------------------------------------------------------------------

  #startSound() {
    if (this.#audio) {
      this.#audio.context.resume();
      return;
    }
    if (this.getAttribute('music') === 'off') return;
    let context;
    try {
      context = new AudioContext({ latencyHint: 'interactive', sampleRate: 44100 });
    } catch {
      return;
    }
    const volume = context.createGain();
    volume.connect(context.destination);
    this.#audio = { context, volume };
    this.#level();
    // (A page that isn't https has no worklets, so no sound.)
    if (!context.audioWorklet) return console.info('badterm: sound needs a page served over https');
    context.audioWorklet.addModule(here('./speaker.js')).then(() => {
      const node = new AudioWorkletNode(context, 'badterm-speaker', { numberOfInputs: 0, outputChannelCount: [2] });
      node.connect(volume);
      const { port1, port2 } = new MessageChannel();
      node.port.postMessage({ port: port1 }, [port1]);
      this.#post({ do: 'sound', port: port2, on: context.state === 'running' }, [port2]);
      context.onstatechange = () => this.#post({ do: 'sound', on: context.state === 'running' });
    }, (e) => console.warn('badterm: no sound:', e));
    context.resume();
  }

  #level() {
    if (!this.#audio) return;
    const level = Math.min(1, Math.max(0, parseFloat(this.getAttribute('volume') ?? '1') || 0));
    this.#audio.volume.gain.setTargetAtTime(this.#muted ? 0 : level, this.#audio.context.currentTime, 0.01);
  }

  // ---- Keyboard and mouse -------------------------------------------------------

  #listen() {
    const { canvas, keys, box } = this.#parts;
    keys.addEventListener('keydown', (e) => this.#key(e));
    keys.addEventListener('input', (e) => this.#typed(e));
    keys.addEventListener('compositionend', () => this.#typed({}));
    keys.addEventListener('paste', (e) => {
      e.preventDefault();
      const text = e.clipboardData.getData('text/plain');
      if (text) this.#post({ do: 'paste', text });
    });

    const at = (e) => {
      const r = canvas.getBoundingClientRect();
      const scale = this.#parts.scale ?? devicePixelRatio;
      const mods = (e.shiftKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.altKey ? 4 : 0);
      return { do: 'mouse', x: (e.clientX - r.left) * scale, y: (e.clientY - r.top) * scale, mods };
    };
    const send = (kind, e, button = 0) => this.#post({ ...at(e), kind, button });
    let tap = null;
    canvas.addEventListener('pointerdown', (e) => {
      this.#audio?.context.resume();
      // A finger scrolls the page as ever; only a tap is a click.
      if (e.pointerType === 'touch') return (tap = e);
      e.preventDefault();
      this.focus();
      canvas.setPointerCapture(e.pointerId);
      if (e.button <= 2) send(0, e, e.button);
    });
    canvas.addEventListener('pointermove', (e) => {
      if (e.pointerType !== 'touch' && (this.#mouse || e.buttons)) send(2, e);
    });
    canvas.addEventListener('pointerup', (e) => {
      // (A finger gives leave to play sound when it is lifted.)
      this.#audio?.context.resume();
      if (e.pointerType !== 'touch') return e.button <= 2 && send(1, e, e.button);
      if (!tap || Math.hypot(e.clientX - tap.clientX, e.clientY - tap.clientY) > 10) return;
      this.focus();
      if (this.#mouse) {
        send(0, e);
        send(1, e);
      }
    });
    canvas.addEventListener('contextmenu', (e) => this.#mouse && e.preventDefault());
    canvas.addEventListener('wheel', (e) => {
      // Without anything here to scroll, the wheel is the page's.
      if (!this.#mouse && !(this.#online && this.#number('scrollback', 2000) > 0)) return;
      e.preventDefault();
      this.#wheel += e.deltaY * (e.deltaMode === 1 ? 40 : 1);
      for (; Math.abs(this.#wheel) >= 40; this.#wheel -= Math.sign(this.#wheel) * 40) send(this.#wheel < 0 ? 3 : 4, e);
    }, { passive: false });
    box.addEventListener('dragover', (e) => this.#online && e.preventDefault());
    box.addEventListener('drop', (e) => {
      if (!this.#online) return;
      e.preventDefault();
      this.#sendFiles(e.dataTransfer.files);
    });
  }

  #key(e) {
    // An input method is at work, or a phone: the text comes by itself.
    if (e.isComposing || e.key === 'Process' || e.key === 'Unidentified' || e.key === 'Dead') return;
    this.#audio?.context.resume();
    if (!this.#online) {
      if (e.key === 'Enter' && !this.#calling) {
        e.preventDefault();
        this.call();
      }
      return;
    }
    const altgr = e.getModifierState('AltGraph');
    const one = [...e.key].length === 1;
    if (e.altKey && e.key === 'Enter') {
      e.preventDefault();
      return void this.toggleFullscreen();
    }
    // Left to the browser: Cmd, Alt (but a Mac's Option types letters), its
    // own copy, paste and tools, and Shift-Insert, which pastes.
    if (e.metaKey || (e.altKey && !altgr && !(MAC && one))) return;
    if (e.ctrlKey && e.shiftKey && /^[cvijk]$/i.test(e.key)) return;
    if (e.shiftKey && e.key === 'Insert') return;
    if (!one && !KEYS.has(e.key)) return;
    e.preventDefault();
    e.stopPropagation();
    const ctrl = (e.ctrlKey && !altgr) || this.#sticky;
    this.#stick(false);
    this.#post({ do: 'key', key: e.key, mods: (e.shiftKey ? 1 : 0) | (ctrl ? 2 : 0) });
  }

  /** Text that came without a key: an input method's, or a phone's. */
  #typed(e) {
    if (e.isComposing) return;
    const { keys } = this.#parts;
    const text = keys.value.replaceAll(BLANK, '');
    const gone = e.inputType === 'deleteContentBackward' && !keys.value.includes(BLANK);
    keys.value = BLANK;
    keys.setSelectionRange(1, 1);
    if (gone) this.#post({ do: 'key', key: 'Backspace', mods: 0 });
    else if (this.#sticky && text) this.#post({ do: 'key', key: text[0], mods: 2 });
    else if (text) this.#post({ do: 'type', text });
    this.#stick(false);
  }

  #stick(on) {
    this.#sticky = on;
    this.#parts.ctrl?.setAttribute('aria-pressed', on);
  }

  async #copy(text) {
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      this.#toast('Copied');
    } catch {
      this.#toast('The browser would not allow copying');
    }
  }

  // ---- Files ----------------------------------------------------------------------

  #askFiles() {
    const choose = () => {
      const input = make('input', { type: 'file', multiple: true });
      input.onchange = () => this.#sendFiles(input.files);
      input.click();
    };
    const decline = () => {
      this.#post({ do: 'decline' });
      this.#panel('');
      this.focus();
    };
    this.#panel('The BBS is ready for your files.', ['Choose files', choose, 'main'], ['Cancel', decline]);
  }

  async #sendFiles(list) {
    const files = await Promise.all([...list].map(async (f) => ({ name: f.name, data: new Uint8Array(await f.arrayBuffer()) })));
    if (files.length) this.#post({ do: 'upload', files }, files.map((f) => f.data.buffer));
    this.focus();
  }

  #received({ name, data }) {
    const url = URL.createObjectURL(new Blob([data]));
    this.#files.push(url);
    const { saved } = this.#parts;
    const link = make('a', { href: url, download: name, className: 'save', textContent: `Save ${name} (${amount(data.length)})` });
    if (!saved.childElementCount) {
      const finished = make('button', { type: 'button', textContent: 'Done' });
      finished.onclick = () => {
        this.#files.splice(0).forEach((u) => URL.revokeObjectURL(u));
        saved.replaceChildren();
        saved.hidden = true;
        this.focus();
      };
      saved.append(finished);
    }
    saved.prepend(link);
    saved.hidden = false;
  }

  // ---- What there is to press --------------------------------------------------------

  #ready() {
    const label = this.getAttribute('call-label') ?? (this.#name ? `Call ${this.#name}` : 'Call');
    this.#panel(null, [label, () => this.call(), 'main']);
  }

  #say(text) {
    this.#panel(text);
  }

  /** The panel: `text`, and buttons as [label, action, class]. */
  #panel(text, ...buttons) {
    const { panel } = this.#parts;
    // (While a transfer runs only the words change: the button stays put.)
    const key = JSON.stringify(buttons.map((b) => b[0]));
    if (text && key === panel.dataset.key && panel.firstChild?.localName === 'span') {
      panel.firstChild.textContent = text;
      return;
    }
    panel.dataset.key = key;
    panel.replaceChildren(
      ...(text ? [make('span', { textContent: text })] : []),
      ...buttons.map(([label, action, kind = '']) => {
        const b = make('button', { type: 'button', textContent: label, className: kind });
        b.onclick = action;
        return b;
      }),
    );
  }

  #toast(text) {
    const { toast } = this.#parts;
    toast.textContent = text;
    toast.hidden = false;
    clearTimeout(this.toasting);
    this.toasting = setTimeout(() => (toast.hidden = true), 2500);
  }

  #drawBar() {
    const { bar, state } = this.#parts ?? {};
    if (!bar || this.getAttribute('controls') === 'off') return;
    state.textContent = this.#online ? `Connected${this.#name && ` to ${this.#name}`}` : this.#name;
    const button = (name, label, action) => {
      const b = make('button', { type: 'button', title: label }, icon(name));
      b.setAttribute('aria-label', label);
      b.onclick = () => {
        action();
        this.focus();
      };
      return b;
    };
    const muted = this.#muted;
    bar.replaceChildren(
      button(muted ? 'silent' : 'sound', muted ? 'Turn the sound on' : 'Turn the sound off', () => (this.muted = !muted)),
      ...(this.requestFullscreen ? [button('full', 'Full screen', () => this.toggleFullscreen())] : []),
      ...(this.#online ? [button('hangup', 'Hang up', () => this.hangUp())] : []),
    );
  }

  /** For phones and tablets: the keys theirs haven't got. */
  #drawKeys() {
    const { row } = this.#parts;
    const key = (label, name) => {
      const b = make('button', { type: 'button', textContent: label });
      b.setAttribute('aria-label', name);
      // (Not letting go of the text field keeps the phone's keyboard up.)
      b.onpointerdown = (e) => e.preventDefault();
      b.onclick = () => (name === 'Control' ? this.#stick(!this.#sticky) : this.#post({ do: 'key', key: name, mods: 0 }));
      return b;
    };
    this.#parts.ctrl = key('Ctrl', 'Control');
    row.replaceChildren(
      key('Esc', 'Escape'),
      key('Tab', 'Tab'),
      this.#parts.ctrl,
      key('←', 'ArrowLeft'),
      key('↑', 'ArrowUp'),
      key('↓', 'ArrowDown'),
      key('→', 'ArrowRight'),
      key('PgUp', 'PageUp'),
      key('PgDn', 'PageDown'),
      key('Enter', 'Enter'),
    );
  }
}

if (!customElements.get('badterm-terminal')) customElements.define('badterm-terminal', BadTermTerminal);
