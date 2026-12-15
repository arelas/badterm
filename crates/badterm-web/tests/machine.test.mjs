// The built module, run in Node: node --test crates/badterm-web/tests/*.mjs
// (after build.sh). Set BADTERM_WEB to test another build's folder.

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const root = new URL('../../../', import.meta.url).pathname;
const version = /^version = "(.*)"$/m.exec(readFileSync(join(root, 'Cargo.toml'), 'utf8'))[1];
const dist = process.env.BADTERM_WEB ?? join(root, `dist/web/badterm-${version}`);
const { Machine } = await import(join(dist, 'machine.js'));
const module = new WebAssembly.Module(readFileSync(join(dist, 'badterm.wasm')));

const latin = (s) => Uint8Array.from(s, (c) => c.charCodeAt(0));
const string = (b) => Buffer.from(b ?? []).toString('latin1');

async function call(options = {}) {
  const m = await Machine.start(module);
  m.begin({ name: 'Test', host: 'test', port: 23, ...options });
  m.x.bt_connected();
  return m;
}

test('telnet is negotiated, and the screen shows what came', async () => {
  const m = await call();
  m.receive(latin('\xff\xfd\x18\xff\xfa\x18\x01\xff\xf0\xff\xfd\x1f\x1b[2J\x1b[1;1H\x1b[1;33mHello, web\x1b[6n'));
  const out = string(m.output());
  assert.match(out, /\xff\xfb\x18\xff\xfa\x18\x00ANSI\xff\xf0/);
  assert.match(out, /\xff\xfa\x1f\x00\x50\x00\x19\xff\xf0/);
  assert.match(out, /\x1b\[1;11R/);
  assert.equal(m.text().split('\n')[0], 'Hello, web');
});

test('it says it is BadTerm, plays Opus, and takes files in pieces', async () => {
  const m = await call();
  m.receive(latin('\x1b[c\x1b[>q\x1b[?33h\x1b[=2n'));
  const who = string(m.output());
  assert.match(who, /\x1b\[=67;84;101;114;109;/);
  assert.ok(who.includes(`\x1bP>|BadTerm ${version}\x1b\\`), who);
  assert.match(who, /\x1b\[=2;7;25;33n/);
  m.receive(latin('\x1b_SyncTERM:Q;libsndfile\x1b\\\x1b_SyncTERM:Q;CacheAppend\x1b\\\x1b_SyncTERM:Q;libsndfileFormat;32;100\x1b\\'));
  assert.equal(string(m.output()), '\x1b[=7;100;1n\x1b[=7;102;1n\x1b[=7;101;32;100;1n');
});

test('keys', async () => {
  const m = await call();
  for (const [key, mods, want] of [
    ['a', 0, 'a'],
    ['A', 1, 'A'],
    ['c', 2, '\x03'],
    ['Enter', 0, '\r\0'],
    ['ArrowUp', 0, '\x1b[A'],
    ['F1', 0, '\x1bOP'],
    ['é', 0, '\x82'],
  ]) {
    assert.ok(m.key(key, mods), key);
    assert.equal(string(m.output()), want, key);
  }
  assert.equal(m.key('MediaPlay', 0), false);
});

/** A second of a 440 Hz tone, as a WAV. */
function wav() {
  const n = 44100;
  const b = Buffer.alloc(44 + n * 2);
  b.write('RIFF', 0);
  b.writeUInt32LE(36 + n * 2, 4);
  b.write('WAVEfmt ', 8);
  b.writeUInt32LE(16, 16);
  b.writeUInt16LE(1, 20);
  b.writeUInt16LE(1, 22);
  b.writeUInt32LE(n, 24);
  b.writeUInt32LE(n * 2, 28);
  b.writeUInt16LE(2, 32);
  b.writeUInt16LE(16, 34);
  b.write('data', 36);
  b.writeUInt32LE(n * 2, 40);
  for (let i = 0; i < n; i++) b.writeInt16LE(Math.round(Math.sin((i * 440 * 2 * Math.PI) / n) * 20000), 44 + i * 2);
  return b;
}

const peak = (samples) => samples.reduce((m, s) => Math.max(m, Math.abs(s)), 0);

test('sounds are cached, listed and played', async () => {
  const m = await call();
  const kept = [];
  m.files.onwritten = (p) => kept.push(p);
  const song = wav();
  // Whole, then another in pieces.
  m.receive(latin(`\x1b_SyncTERM:C;S;one.wav;${song.toString('base64')}\x1b\\`));
  for (let at = 0; at < song.length; at += 30000) {
    const piece = song.subarray(at, at + 30000).toString('base64');
    m.receive(latin(`\x1b_SyncTERM:C;Append;two.wav;${at};${song.length};${piece}\x1b\\`));
  }
  assert.deepEqual(kept.filter((p) => !p.includes('.staging')), ['cache/one.wav', 'cache/two.wav']);
  m.receive(latin('\x1b_SyncTERM:C;L;*.wav\x1b\\'));
  const list = string(m.output());
  assert.match(list, /\none\.wav\t([0-9a-f]{32})\ntwo\.wav\t\1\n/);
  assert.equal(m.x.bt_audible(), 0);
  m.receive(latin('\x1b_SyncTERM:A;Load;S=1;two.wav\x1b\\\x1b_SyncTERM:A;Queue;S=1;C=2\x1b\\'));
  assert.equal(m.x.bt_audible(), 1);
  const heard = peak(m.mix(4410));
  // 20000/32768 at the channels' -12 dB.
  assert.ok(Math.abs(heard - 0.153) < 0.005, `${heard}`);
});

test('ANSI music plays', async () => {
  const m = await call();
  m.receive(latin('\x1b[|MBT120L4O3CDE\x0e'));
  assert.equal(m.x.bt_audible(), 1);
  assert.ok(peak(m.mix(2048)) > 0.05);
  m.x.bt_closed();
  assert.equal(m.x.bt_audible(), 0, 'it stops with the call');
});

test('slow formats are decoded by another instance', async (t) => {
  const file = process.env.BADTERM_OPUS;
  if (!file) return t.skip('set BADTERM_OPUS to an Ogg Opus file');
  const [m, decoder] = [await call(), await Machine.start(module)];
  m.receive(latin(`\x1b_SyncTERM:A;LoadBlob;S=3;${readFileSync(file).toString('base64')}\x1b\\\x1b_SyncTERM:A;Queue;S=3;C=2\x1b\\`));
  const job = m.undecoded();
  assert.equal(peak(m.mix(512)), 0, 'silent until it is decoded');
  const began = performance.now();
  const pcm = decoder.decode(job.data);
  t.diagnostic(`${(pcm.length / 88200).toFixed(2)} s of sound decoded in ${(performance.now() - began).toFixed(1)} ms`);
  m.decoded(job.id, pcm);
  let loudest = 0;
  for (let i = 0; i < 40; i++) loudest = Math.max(loudest, peak(m.mix(1024)));
  const want = (peak(pcm.subarray(0, 40 * 1024 * 2)) / 32768) * 10 ** (-12 / 20);
  assert.ok(want > 0 && Math.abs(loudest / want - 1) < 0.05, `${loudest}, not ${want}`);
});

test('frames are drawn when something changed, and only then', async () => {
  const m = await call();
  m.receive(latin('\x1b[?25l'));
  assert.ok(m.draw());
  assert.equal(m.draw(), null);
  m.receive(latin('\x1b[1;1H\x1b[44m '));
  const { width, height, pixels } = m.draw();
  assert.deepEqual([width, height], [640, 400]);
  assert.deepEqual([...pixels.subarray(0, 3)], [0xaa, 0, 0], 'blue, as B G R');
});

/** Run lrzsz's `program` against a call until it exits. */
async function transfer(m, program, args, cwd, each = () => {}) {
  const child = spawn(program, args, { cwd, stdio: ['pipe', 'pipe', 'ignore'] });
  child.stdin.on('error', () => {});
  const events = [];
  const pump = () => {
    const out = m.output();
    if (out) child.stdin.write(out);
    for (const e of m.events()) {
      events.push(e);
      each(e);
    }
    const more = m.output();
    if (more) child.stdin.write(more);
  };
  child.stdout.on('data', (d) => {
    m.receive(d);
    pump();
  });
  await new Promise((resolve) => child.on('close', resolve));
  pump();
  return events;
}

const lrzsz = ['sz', 'lsz'].find((p) => spawnSync(p, ['--version']).status === 0);

test('ZMODEM, both ways', async (t) => {
  if (!lrzsz) return t.skip('no lrzsz');
  const dir = mkdtempSync(join(tmpdir(), 'badterm-web-'));
  const data = Buffer.from(Array.from({ length: 200000 }, (_, i) => (i * 7919) >> 5));
  writeFileSync(join(dir, 'there.bin'), data);
  const raw = { telnet: false };
  const down = await call(raw);
  let events = await transfer(down, lrzsz, ['there.bin'], dir);
  const done = events.find((e) => e.type === 'done');
  assert.deepEqual([done.sending, done.error, done.files], [false, null, ['/downloads/there.bin']]);
  assert.ok(data.equals(down.files.get('downloads/there.bin')));

  const up = await call(raw);
  up.files.put('uploads/back.bin', new Uint8Array(data));
  events = await transfer(up, lrzsz.replace('sz', 'rz'), [], dir, (e) => {
    if (e.type === 'upload') up.upload(['/uploads/back.bin']);
  });
  assert.equal(events.find((e) => e.type === 'done').error, null);
  assert.ok(data.equals(readFileSync(join(dir, 'back.bin'))), readdirSync(dir).join(' '));
});
