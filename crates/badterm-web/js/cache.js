// The sounds and pictures a BBS has sent, kept between visits (IndexedDB),
// so a BBS that asks what is here (SyncTERM's C;L) needn't send them again.
// The terminal holds the files in memory during a call; this is the copy
// on disk. Without storage (a private window), it just keeps nothing.

const STORE = 'files';
/** What is kept from one visit to the next, at most: the least recently
 *  used go first. (A call may hold more; see CACHE_MAX in src/web.rs.) */
const KEEP = 64 << 20;

const done = (request) =>
  new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });

export class Cache {
  /** The cache for one BBS ("host_port"). */
  static async open(bbs) {
    try {
      const request = indexedDB.open('badterm', 1);
      request.onupgradeneeded = () => request.result.createObjectStore(STORE);
      return new Cache(await done(request), bbs);
    } catch (e) {
      console.info(`badterm: keeping no files (${e})`);
      return new Cache(null, bbs);
    }
  }

  constructor(db, bbs) {
    this.db = db;
    this.bbs = bbs;
    this.used = new Set();
  }

  store(mode) {
    return this.db.transaction(STORE, mode).objectStore(STORE);
  }

  async attempt(work) {
    if (!this.db) return undefined;
    try {
      return await work();
    } catch (e) {
      console.info(`badterm: the file cache: ${e}`);
      return undefined;
    }
  }

  /** Put what is kept in `files`, under cache/, and keep it in step. */
  async attach(files) {
    const range = IDBKeyRange.bound([this.bbs], [this.bbs, []]);
    const kept = await this.attempt(async () => {
      const store = this.store('readonly');
      const [keys, values] = await Promise.all([done(store.getAllKeys(range)), done(store.getAll(range))]);
      return keys.map((k, i) => ({ name: k[1], ...values[i] })).sort((a, b) => b.at - a.at);
    });
    let total = 0;
    for (const f of kept ?? []) {
      total += f.data.length;
      if (total > KEEP) this.remove(f.name);
      else files.put(`cache/${f.name}`, f.data);
    }
    // (Not .staging/, where a file waits for the rest of itself.)
    const name = (path) => /^cache\/([^/]+)$/.exec(path)?.[1];
    files.onwritten = (path) => {
      const n = name(path);
      if (n) this.put(n, files.get(path).slice());
    };
    files.onread = (path) => {
      const n = name(path);
      if (n && !this.used.has(n)) {
        this.used.add(n);
        this.touch(n);
      }
    };
    files.onremoved = (path) => {
      const n = name(path);
      if (n) this.remove(n);
    };
  }

  put(name, data) {
    this.used.add(name);
    return this.attempt(() => done(this.store('readwrite').put({ data, at: Date.now() }, [this.bbs, name])));
  }

  /** It was used now: it goes last when there is no room. */
  touch(name) {
    return this.attempt(async () => {
      const store = this.store('readwrite');
      const value = await done(store.get([this.bbs, name]));
      if (value) await done(store.put({ ...value, at: Date.now() }, [this.bbs, name]));
    });
  }

  remove(name) {
    return this.attempt(() => done(this.store('readwrite').delete([this.bbs, name])));
  }
}
