// What the WebAssembly module asks of an operating system: a clock, random
// numbers, and files, which here are kept in memory. This is the part of
// WASI preview 1 that BadTerm uses, no more.

const OK = 0, BADF = 8, EXIST = 20, INVAL = 28, ISDIR = 31, NOENT = 44, NOTDIR = 54;
const DIRECTORY = 3, REGULAR = 4, CHARACTER = 2;

/** An in-memory file system. Paths have no leading slash. */
export class Files {
  constructor() {
    this.files = new Map(); // path -> { data, size, mtime, ino }
    this.dirs = new Set(['', 'cache', 'downloads', 'uploads']);
    this.inode = 10;
    /** Called with a path when a file there is written, read or removed. */
    this.onwritten = () => {};
    this.onread = () => {};
    this.onremoved = () => {};
  }

  put(path, data) {
    this.files.set(path, { data, size: data.length, mtime: Date.now(), ino: this.inode++ });
  }

  get(path) {
    const f = this.files.get(path);
    return f && f.data.subarray(0, f.size);
  }

  remove(path) {
    if (!this.files.delete(path)) return false;
    this.onremoved(path);
    return true;
  }

  /** The names straight inside a folder, with whether each is a folder. */
  list(dir) {
    const prefix = dir ? dir + '/' : '';
    const inside = (p) => p !== '' && p.startsWith(prefix) && !p.slice(prefix.length).includes('/');
    const out = [];
    for (const p of this.dirs) if (inside(p)) out.push([p.slice(prefix.length), true, 1]);
    for (const [p, f] of this.files) if (inside(p)) out.push([p.slice(prefix.length), false, f.ino]);
    return out;
  }
}

/** A path as the module gives it, made plain: no `.`, no `..` past the top. */
function clean(path) {
  const out = [];
  for (const part of path.split('/')) {
    if (part === '..') out.pop();
    else if (part && part !== '.') out.push(part);
  }
  return out.join('/');
}

/** The imports for one instance. Set `memory` once it is made. */
export class Wasi {
  constructor(files) {
    this.fs = files;
    this.memory = null;
    this.open = new Map([
      [0, { std: true }],
      [1, { std: true }],
      [2, { std: true }],
      [3, { dir: '' }],
    ]);
    this.next = 4;
    this.line = '';
    const bind = (name) => this[name].bind(this);
    this.imports = { wasi_snapshot_preview1: new Proxy({}, { get: (_, name) => (name in this ? bind(name) : undefined) }) };
  }

  view() {
    return new DataView(this.memory.buffer);
  }

  bytes(at, len) {
    return new Uint8Array(this.memory.buffer, at, len);
  }

  path(fd, at, len) {
    const dir = this.open.get(fd);
    const name = new TextDecoder().decode(this.bytes(at, len));
    return clean(`${dir?.dir ?? ''}/${name}`);
  }

  // ---- The rest of the machine --------------------------------------------

  random_get(at, len) {
    // (getRandomValues gives at most 64 KB at a time.)
    for (let i = 0; i < len; i += 65536) crypto.getRandomValues(this.bytes(at + i, Math.min(65536, len - i)));
    return OK;
  }

  environ_sizes_get(count, size) {
    this.view().setUint32(count, 0, true);
    this.view().setUint32(size, 0, true);
    return OK;
  }

  environ_get() {
    return OK;
  }

  clock_time_get(id, _precision, out) {
    const ms = id === 0 ? Date.now() : performance.now();
    this.view().setBigUint64(out, BigInt(Math.round(ms * 1e6)), true);
    return OK;
  }

  proc_exit(code) {
    throw new Error(`BadTerm stopped (${code})`);
  }

  // ---- Open files -----------------------------------------------------------

  fd_prestat_get(fd, out) {
    if (fd !== 3) return BADF;
    this.view().setUint32(out, 0, true);
    this.view().setUint32(out + 4, 1, true);
    return OK;
  }

  fd_prestat_dir_name(fd, at, len) {
    if (fd !== 3) return BADF;
    if (len < 1) return INVAL;
    this.bytes(at, 1)[0] = 47; // "/"
    return OK;
  }

  fd_fdstat_get(fd, out) {
    const f = this.open.get(fd);
    if (!f) return BADF;
    const v = this.view();
    v.setUint8(out, f.std ? CHARACTER : f.dir !== undefined ? DIRECTORY : REGULAR);
    v.setUint16(out + 2, f.append ? 1 : 0, true);
    v.setBigUint64(out + 8, ~0n, true);
    v.setBigUint64(out + 16, ~0n, true);
    return OK;
  }

  stat(out, type, size, mtime, ino) {
    this.bytes(out, 64).fill(0);
    const v = this.view();
    const ns = BigInt(Math.round(mtime)) * 1000000n;
    v.setBigUint64(out + 8, BigInt(ino), true);
    v.setUint8(out + 16, type);
    v.setBigUint64(out + 24, 1n, true);
    v.setBigUint64(out + 32, BigInt(size), true);
    for (const at of [40, 48, 56]) v.setBigUint64(out + at, ns, true);
    return OK;
  }

  fd_filestat_get(fd, out) {
    const f = this.open.get(fd);
    if (!f) return BADF;
    if (f.std) return this.stat(out, CHARACTER, 0, 0, 1);
    if (f.dir !== undefined) return this.stat(out, DIRECTORY, 0, 0, 1);
    return this.stat(out, REGULAR, f.file.size, f.file.mtime, f.file.ino);
  }

  fd_close(fd) {
    const f = this.open.get(fd);
    if (!f) return BADF;
    this.open.delete(fd);
    if (f.written) this.fs.onwritten(f.path);
    return OK;
  }

  fd_seek(fd, offset, whence, out) {
    const f = this.open.get(fd);
    if (!f?.file) return BADF;
    const to = [0, f.at, f.file.size][whence] + Number(offset);
    if (!(to >= 0)) return INVAL;
    f.at = to;
    this.view().setBigUint64(out, BigInt(to), true);
    return OK;
  }

  /** The buffers of a scatter/gather list. */
  *vecs(at, count) {
    for (let i = 0; i < count; i++) {
      const v = this.view();
      yield [v.getUint32(at + i * 8, true), v.getUint32(at + i * 8 + 4, true)];
    }
  }

  fd_read(fd, iovs, count, out) {
    const f = this.open.get(fd);
    if (!f) return BADF;
    if (f.dir !== undefined) return ISDIR;
    let total = 0;
    if (f.file) {
      for (const [at, len] of this.vecs(iovs, count)) {
        const n = Math.min(len, Math.max(0, f.file.size - f.at));
        this.bytes(at, n).set(f.file.data.subarray(f.at, f.at + n));
        f.at += n;
        total += n;
        if (n < len) break;
      }
    }
    this.view().setUint32(out, total, true);
    return OK;
  }

  fd_write(fd, iovs, count, out) {
    const f = this.open.get(fd);
    if (!f) return BADF;
    if (f.dir !== undefined) return ISDIR;
    let total = 0;
    for (const [at, len] of this.vecs(iovs, count)) {
      if (f.std) this.print(this.bytes(at, len));
      else this.write(f, this.bytes(at, len));
      total += len;
    }
    this.view().setUint32(out, total, true);
    return OK;
  }

  write(f, bytes) {
    const file = f.file;
    if (f.append) f.at = file.size;
    const end = f.at + bytes.length;
    if (end > file.data.length) {
      const grown = new Uint8Array(Math.max(end, file.data.length * 2));
      grown.set(file.data.subarray(0, file.size));
      file.data = grown;
    }
    file.data.set(bytes, f.at);
    f.at = end;
    file.size = Math.max(file.size, end);
    file.mtime = Date.now();
    f.written = true;
  }

  /** The module's own messages (a panic's, above all). */
  print(bytes) {
    this.line += new TextDecoder().decode(bytes);
    const lines = this.line.split('\n');
    this.line = lines.pop();
    for (const l of lines) console.warn(`badterm: ${l}`);
  }

  fd_readdir(fd, buf, len, cookie, out) {
    const f = this.open.get(fd);
    if (!f) return BADF;
    if (f.dir === undefined) return NOTDIR;
    // One listing for the whole read, whatever changes meanwhile.
    if (cookie === 0n || !f.entries) f.entries = this.fs.list(f.dir);
    let at = 0;
    for (let i = Number(cookie); i < f.entries.length && at < len; i++) {
      const [name, dir, ino] = f.entries[i];
      const text = new TextEncoder().encode(name);
      const entry = new Uint8Array(24 + text.length);
      const v = new DataView(entry.buffer);
      v.setBigUint64(0, BigInt(i + 1), true);
      v.setBigUint64(8, BigInt(ino), true);
      v.setUint32(16, text.length, true);
      v.setUint8(20, dir ? DIRECTORY : REGULAR);
      entry.set(text, 24);
      // (A last entry cut short is how it learns there is more.)
      const n = Math.min(entry.length, len - at);
      this.bytes(buf + at, n).set(entry.subarray(0, n));
      at += n;
    }
    this.view().setUint32(out, at, true);
    return OK;
  }

  // ---- Paths ----------------------------------------------------------------

  path_open(fd, _follow, at, len, how, _rights, _inherit, flags, out) {
    const path = this.path(fd, at, len);
    const [create, directory, exclusive, truncate] = [how & 1, how & 2, how & 4, how & 8];
    let entry;
    if (this.fs.dirs.has(path)) {
      if (create && exclusive) return EXIST;
      entry = { dir: path };
    } else {
      if (directory) return this.fs.files.has(path) ? NOTDIR : NOENT;
      const had = this.fs.files.has(path);
      if (had && exclusive) return EXIST;
      if (!had) {
        const parent = path.slice(0, Math.max(0, path.lastIndexOf('/')));
        if (!create || !this.fs.dirs.has(parent)) return NOENT;
        this.fs.put(path, new Uint8Array(0));
      }
      const file = this.fs.files.get(path);
      if (truncate) file.size = 0;
      entry = { file, path, at: 0, append: (flags & 1) !== 0, written: !had || truncate !== 0 };
      if (!entry.written) this.fs.onread(path);
    }
    this.open.set(this.next, entry);
    this.view().setUint32(out, this.next++, true);
    return OK;
  }

  path_create_directory(fd, at, len) {
    const path = this.path(fd, at, len);
    if (this.fs.dirs.has(path) || this.fs.files.has(path)) return EXIST;
    this.fs.dirs.add(path);
    return OK;
  }

  path_filestat_get(fd, _follow, at, len, out) {
    const path = this.path(fd, at, len);
    if (this.fs.dirs.has(path)) return this.stat(out, DIRECTORY, 0, 0, 1);
    const f = this.fs.files.get(path);
    return f ? this.stat(out, REGULAR, f.size, f.mtime, f.ino) : NOENT;
  }

  path_rename(fd, at, len, toFd, toAt, toLen) {
    const [from, to] = [this.path(fd, at, len), this.path(toFd, toAt, toLen)];
    const f = this.fs.files.get(from);
    if (!f) return NOENT;
    if (this.fs.dirs.has(to)) return ISDIR;
    this.fs.files.delete(from);
    this.fs.files.set(to, f);
    this.fs.onremoved(from);
    this.fs.onwritten(to);
    return OK;
  }

  path_unlink_file(fd, at, len) {
    const path = this.path(fd, at, len);
    if (this.fs.dirs.has(path)) return ISDIR;
    return this.fs.remove(path) ? OK : NOENT;
  }
}
