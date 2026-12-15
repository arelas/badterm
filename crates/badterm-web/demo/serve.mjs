// The demo page and a stand-in board to call, for trying and testing
// BadTerm for the web: node crates/badterm-web/demo/serve.mjs
// (after build.sh), then open http://127.0.0.1:8794/
//
// Only for this machine. The page is sent with a strict
// Content-Security-Policy, so a change that would need a looser one shows.

import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';

const demo = dirname(fileURLToPath(import.meta.url));
const root = join(demo, '../../..');
const version = /^version = "(.*)"$/m.exec(readFileSync(join(root, 'Cargo.toml'), 'utf8'))[1];
const dist = process.env.BADTERM_WEB ?? join(root, `dist/web/badterm-${version}`);
const PAGE = Number(process.env.PAGE_PORT ?? 8794);
const BOARD = Number(process.env.BOARD_PORT ?? 8795);
// An Ogg Opus file for the board to play in place of its own tune.
const OPUS = process.env.BADTERM_OPUS;
const TUNE = OPUS ? 'tune.opus' : 'tune.wav';

const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm' };
const CSP = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'self'";

createServer((request, response) => {
  const path = normalize(decodeURIComponent(new URL(request.url, 'http://x').pathname)).replace(/^\/+/, '') || 'index.html';
  const file = path.startsWith('badterm/') ? join(dist, path.slice(8)) : join(demo, path);
  if (path.includes('..') || !existsSync(file) || !TYPES[extname(file)]) {
    response.writeHead(404).end('not found');
    return;
  }
  response.writeHead(200, {
    'Content-Type': TYPES[extname(file)],
    'Content-Security-Policy': CSP,
    'X-Content-Type-Options': 'nosniff',
    'Cache-Control': 'no-cache',
  });
  response.end(readFileSync(file));
}).listen(PAGE, '127.0.0.1', () => console.log(`http://127.0.0.1:${PAGE}/`));

// ---- A WebSocket server: as much of RFC 6455 as a terminal needs -------------

function websocket(socket, hear, gone) {
  let buffer = Buffer.alloc(0);
  let message = [];
  const frame = (op, data) => {
    const n = data.length;
    const head = Buffer.alloc(n < 126 ? 2 : n < 65536 ? 4 : 10);
    head[0] = 0x80 | op;
    if (n < 126) head[1] = n;
    else if (n < 65536) {
      head[1] = 126;
      head.writeUInt16BE(n, 2);
    } else {
      head[1] = 127;
      head.writeBigUInt64BE(BigInt(n), 2);
    }
    if (!socket.destroyed) socket.write(Buffer.concat([head, data]));
  };
  socket.on('data', (d) => {
    buffer = Buffer.concat([buffer, d]);
    for (;;) {
      if (buffer.length < 2) return;
      let [n, at] = [buffer[1] & 127, 2];
      if (n === 126) {
        if (buffer.length < 4) return;
        [n, at] = [buffer.readUInt16BE(2), 4];
      } else if (n === 127) {
        if (buffer.length < 10) return;
        [n, at] = [Number(buffer.readBigUInt64BE(2)), 10];
      }
      if (buffer.length < at + 4 + n) return;
      const mask = buffer.subarray(at, at + 4);
      const data = Buffer.from(buffer.subarray(at + 4, at + 4 + n)).map((b, i) => b ^ mask[i & 3]);
      const [op, last] = [buffer[0] & 15, buffer[0] & 128];
      buffer = buffer.subarray(at + 4 + n);
      if (op === 8) {
        frame(8, data);
        return void socket.end();
      }
      if (op === 9) frame(10, data);
      if (op <= 2) message.push(data);
      if (op <= 2 && last) {
        hear(Buffer.concat(message));
        message = [];
      }
    }
  });
  socket.on('close', gone);
  socket.on('error', () => {});
  return {
    send: (d) => frame(2, typeof d === 'string' ? Buffer.from(d, 'latin1') : d),
    close: () => {
      frame(8, Buffer.from([3, 232]));
      socket.end();
    },
  };
}

// ---- The board -----------------------------------------------------------------

/** `seconds` of a chord, as a stereo WAV. */
function tune(seconds) {
  const n = Math.round(44100 * seconds);
  const b = Buffer.alloc(44 + n * 4);
  b.write('RIFF', 0);
  b.writeUInt32LE(36 + n * 4, 4);
  b.write('WAVEfmt ', 8);
  [16, 0x00020001, 44100, 176400, 0x00100004].forEach((v, i) => b.writeUInt32LE(v, 16 + i * 4));
  b.write('data', 36);
  b.writeUInt32LE(n * 4, 40);
  for (let i = 0; i < n; i++) {
    const t = i / 44100;
    const v = [220, 277.18, 329.63, 440].reduce((s, f, k) => s + Math.sin(2 * Math.PI * f * t) * (0.5 + 0.5 * Math.sin(t * 2 + k)), 0);
    b.writeInt16LE(Math.round(v * 6000), 44 + i * 4);
    b.writeInt16LE(Math.round(v * 6000), 46 + i * 4);
  }
  return b;
}

const MENU = [
  '\x1b[0m\x1b[2J\x1b[H\x1b[1;33mThe test board\x1b[0m\r\n',
  ' A  an animation at 120 frames a second (any key ends it)',
  ' S  a sound file, kept and played          T  ANSI music',
  ' M  the mouse (any key ends it)            X  silence',
  ' D  download a file by ZMODEM              U  upload one',
  ' Q  hang up',
  '',
  'Your choice: ',
].join('\r\n');

function plasma(t) {
  let out = '\x1b[?25l';
  for (let y = 0; y < 24; y++) {
    out += `\x1b[${y + 1};1H`;
    for (let x = 0; x < 80; x++) {
      const v = (a) => Math.round(127 + 127 * Math.sin(a));
      const [r, g, b] = [v(x / 9 + t * 2), v(y / 5 - t * 3 + x / 20), v((x + y) / 12 + t)];
      out += x % 2 ? '\xb0' : `\x1b[48;2;${r >> 1};${g >> 1};${b >> 1};38;2;${r};${g};${b}m\xb1`;
    }
  }
  return out;
}

function board(send, close) {
  let mode = 'menu';
  let timer;
  let child;
  const say = (text) => send(`${text}`);
  const menu = () => {
    clearTimeout(timer);
    mode = 'menu';
    say(`\x1b[?25h\x1b[?1003l\x1b[?1006l${MENU}`);
  };
  const lrzsz = (program, args) => {
    mode = 'transfer';
    child = spawn(program, args, { cwd: tmpdir(), stdio: ['pipe', 'pipe', 'ignore'] });
    child.stdin.on('error', () => {});
    // (Telnet: a 255 is sent twice.)
    child.stdout.on('data', (d) => send(Buffer.from([...d].flatMap((b) => (b === 255 ? [255, 255] : [b])))));
    child.on('close', () => setTimeout(menu, 300));
    child.on('error', menu);
  };
  send(Buffer.from([255, 251, 1, 255, 251, 3, 255, 253, 24, 255, 253, 31]));
  say('\x1b[?33h');
  menu();
  return {
    hear(data) {
      if (mode === 'transfer') {
        const plain = [];
        for (let i = 0; i < data.length; i++) {
          plain.push(data[i]);
          if (data[i] === 255 && data[i + 1] === 255) i++;
        }
        return child.stdin.write(Buffer.from(plain));
      }
      // Not the terminal's own answers.
      if (data[0] === 255) return undefined;
      const text = data.toString('latin1');
      if (mode === 'mouse' && text.startsWith('\x1b[<')) return say(`\x1b[3;1H${text.slice(2)}\x1b[K`);
      if (mode !== 'menu') return menu();
      switch (text[0].toLowerCase()) {
        case 'a': {
          mode = 'animation';
          // Every frame is sent, each at its own time (or at once, if late).
          const began = performance.now();
          let sent = 0;
          const next = () => {
            if (mode !== 'animation') return;
            send(`${plasma(sent / 120)}\x1b[0m\x1b[25;1Hframe ${++sent}\x1b[K`);
            timer = setTimeout(next, began + (sent * 1000) / 120 - performance.now());
          };
          next();
          break;
        }
        case 's':
          say(`\x1b_SyncTERM:C;S;${TUNE};${(OPUS ? readFileSync(OPUS) : tune(6)).toString('base64')}\x1b\\`);
          say(`\x1b_SyncTERM:A;Load;S=1;${TUNE}\x1b\\\x1b_SyncTERM:A;Queue;S=1;C=2;L\x1b\\`);
          break;
        case 't':
          say('\x1b[|MBT140L8O3CEGO4CO3GEC\x0e');
          break;
        case 'x':
          say('\x1b_SyncTERM:A;Flush;C=2;O=200\x1b\\');
          break;
        case 'm':
          mode = 'mouse';
          say('\x1b[2J\x1b[H\x1b[?1003h\x1b[?1006hMove, click, or turn the wheel.');
          break;
        case 'd':
          lrzsz('sz', [join(root, 'README.md')]);
          break;
        case 'u':
          lrzsz('rz', ['-y']);
          break;
        case 'q':
          say('\r\n\x1b[1;36mGoodbye.\x1b[0m\r\n');
          close();
          break;
      }
      return undefined;
    },
    gone() {
      clearTimeout(timer);
      child?.kill();
    },
  };
}

createServer((_, response) => response.writeHead(426).end('a WebSocket server'))
  .on('upgrade', (request, socket) => {
    const key = request.headers['sec-websocket-key'];
    const accept = createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
    socket.setNoDelay(true);
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
    let there;
    const ws = websocket(socket, (d) => there.hear(d), () => there.gone());
    there = board(ws.send, ws.close);
  })
  .listen(BOARD, '127.0.0.1', () => console.log(`the board: ws://127.0.0.1:${BOARD}/`));
